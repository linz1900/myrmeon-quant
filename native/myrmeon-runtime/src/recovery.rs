//! Durable-replay economic restore and independent venue-tape reconciliation.
//!
//! # What recovery does
//!
//! A restarted Trading Service starts BLOCKED. Its Economic Core must be restored from
//! the durable authority before any sending authority can be re-installed:
//!
//! 1. Read, read-only, the contiguous durable prefix (D) that the independent Journal
//!    committed to PostgreSQL for this stable `stream_id` (`myrmeon_journal.journal_streams` /
//!    `myrmeon_journal.journal_events`). R02: the economic sequence is ONE continuous logical
//!    stream and `epoch` is only the runtime generation, so the per-`(stream, epoch)`
//!    watermark rows hold ABSOLUTE durable prefixes and recovery concatenates epochs
//!    (epoch 1: `1..N`, epoch 2: `N+1..M`, ...) instead of assuming each epoch restarts
//!    at 1. A gap, a digest mismatch, a prefix regression or a sequence regression is a
//!    hard failure (fail closed) - the candidate never fills a gap with invented history.
//! 2. Deserialize each `DomainEvent` and replay it in absolute durable order through a
//!    narrow [`RecoveryKernel`] interface. Events at or below the kernel's current
//!    sequence are already applied (snapshot/partial restore) and are skipped; the first
//!    replayed event must be exactly `kernel.current_sequence() + 1`. The concrete
//!    adapter for `EconomicCore` is one thin implementation of this trait. Replay order
//!    is exactly the durable order and therefore deterministic.
//! 3. Reconcile against the independent simulated-venue trade tape (JSONL written by
//!    `myrmeon-sim-venue`). Every observed native fill that the replayed state does not know
//!    is installed as a `RECOVERY_OBSERVED_*` economic fact; every unresolved fill,
//!    unattributable trade and still-open local order without an observable venue fact
//!    is recorded and keeps the domain blocked. `restore_complete` is only `true` when
//!    all of them are empty and a tape was actually checked.
//!
//! Recovery never appends to the Journal, never creates a second durable path and never
//! fabricates orders or decisions. The Journal's P/R/D, resend and per-epoch watermark
//! behaviour is absolute-sequence based (R02): a new runtime epoch continues the same
//! logical stream at the prior absolute durable prefix `D+1` and the ACK watermarks are
//! absolute.
//!
//! The runtime supplies its authority clock and target epoch. Once the old durable
//! prefix is verified and replayed, reconciliation emits corrections under that target
//! epoch. The Service exposes completion only after the Journal verifies their full
//! durable prefix. The Core retains old receipt identities across each transition.
//!
//! The Economic Core must be constructed with the same static configuration (or the
//! recovery replay must start from the same persisted base state) that produced the
//! durable events; the core's `replay_event` is responsible for idempotently applying
//! the event transitions and rejecting conflicting duplicates.

use crate::jsonutil;
use crate::venue::VenueTerminalWitness;
use myrmeon_core::core::{EconomicCore, ObservedVenueState, ReconcileReport};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{DomainEvent, VenueReportKind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Digest, Side};
use myrmeon_core::json::Json;
use myrmeon_core::simulation::VenueTrade;
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, MonoTime, TimelineId};
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::durable::DurableLog;
use myrmeon_platform::pg::{self, PgConfig, PgConnection, PgError, QueryBudget};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Private, in-memory observation from a restored monitor. The financial FIFO
/// delivers the executions first. This witness is never a replayable ACK.
pub(crate) struct PartialOpen {
    pub(crate) id: myrmeon_core::ids::LogicalOrderId,
    pub(crate) cumulative: Qty,
    pub(crate) fills: Vec<myrmeon_core::event::VenueReport>,
}
pub(crate) type PartialObserver = std::sync::Arc<dyn Fn(PartialOpen) + Send + Sync>;

/// PostgreSQL schema shared with the independent Journal.
pub const JOURNAL_SCHEMA: &str = "myrmeon_journal";
/// Hard bound on the number of replayed events; recovery refuses to allocate unbounded.
pub const DEFAULT_MAX_REPLAY_EVENTS: usize = 2_000_000;

// A controlled full-replay comparison only. No Service selection or checkpoint.
#[cfg(test)]
mod paging;
mod terminal;
mod paper_unsent;
pub(crate) mod paper_settlement;
#[cfg(all(test, feature = "paper-fee-fixtures"))]
pub(crate) mod paper_first_adapter;
mod managed_fee;
mod external_client_hints;
pub mod overlap;
#[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
pub(crate) mod empty_spot;
#[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
pub(crate) mod spot_archive;

/// One local order needs independent observation when its fate, fill detail or
/// reservation is not fully settled locally. This is a read-only projection of
/// the existing Core state (including pending fills via `order_obligation_open`),
/// equivalent to the indexed Core recovery_obligations iterator for a
/// resident row. The late review can also check an immutable order copy.
pub(crate) fn order_needs_recovery_observation(
    core: &EconomicCore,
    order: &myrmeon_core::oms::OrderEntry,
) -> bool {
    order.is_open()
        || !order.terminal_fills_complete()
        || core.order_obligation_open(order)
        || !order.reserved_cash.is_zero()
        || !order.reserved_qty.is_zero()
        || !order.reserved_fee.is_zero()
}

fn paper_venue_terminals<'a>(
    core: &EconomicCore,
    records: &[VenueTerminalWitness],
    approvals: impl Iterator<Item = &'a myrmeon_core::event::ApprovedOrderRef>,
) -> bool {
    use myrmeon_core::ids::{Mode, Product};
    use myrmeon_core::oms::OrderState;

    let scope = &core.config().descriptor;
    if scope.mode != Mode::Paper || scope.product != Product::Spot
        || records.is_empty() || core.archived_order_count() != 0
    {
        return false;
    }
    // The simulator assigns native IDs across this account. Consume each
    // witness once against its original replayed order, including siblings
    // and zero-fill cancellations. Never infer ownership from tape order.
    let mut by_client = BTreeMap::new();
    let mut native = BTreeSet::new();
    for record in records {
        let r = &record.report;
        if r.client_order_id.trim().is_empty() || r.venue_order_id.trim().is_empty()
            || !native.insert(r.venue_order_id.as_str())
            || by_client.insert(r.client_order_id.as_str(), record).is_some()
        {
            return false;
        }
    }
    for approved in approvals {
        let client = approved.client_order_id.as_str();
        let Some(order) = core.order_by_client_id(client) else { return false; };
        let Some(record) = by_client.remove(client) else { return false; };
        let r = &record.report;
        let total = Cash::from(record.cumulative_qty);
        if approved.logical_order_id != order.id || approved.client_order_id != order.client_order_id
            || approved.strategy_instance != order.strategy || approved.side != order.side
            || approved.venue != order.venue || approved.instrument != order.instrument
            || approved.product != order.product || approved.mode != scope.mode
            || approved.domain != scope.risk_domain || order_needs_recovery_observation(core, order)
            || r.account != scope.account || r.venue != scope.venue || r.venue != order.venue
            || r.instrument != order.instrument || r.time.timeline_id != *core.timeline()
            || record.product != scope.product || record.product != order.product
            || order.venue_order_id.as_ref() != Some(&r.venue_order_id)
            || order.terminal_cumulative_qty != Some(total) || order.filled_qty != total
            || r.claim_position.is_some()
        {
            return false;
        }
        match (order.state, r.kind) {
            (OrderState::Filled, VenueReportKind::Filled) => {
                // FILLED carries the last execution, not the cumulative size.
                let Some(fill) = order.fills.last() else { return false; };
                if fill.native_trade_id.trim().is_empty()
                    || r.native_trade_id.as_ref() != Some(&fill.native_trade_id)
                    || !r.qty.is_positive() || fill.venue_order_id != r.venue_order_id
                    || fill.qty != Cash::from(r.qty) || fill.price != r.price
                    || fill.gross_quote != r.gross_quote || fill.fee != r.fee
                    || fill.fee_asset != r.fee_asset || fill.at_ns != r.time.ticks_ns
                {
                    return false;
                }
            }
            (OrderState::Canceled, VenueReportKind::Canceled)
            | (OrderState::Expired, VenueReportKind::Expired)
            | (OrderState::Rejected, VenueReportKind::Rejected) => {
                if r.qty != record.cumulative_qty || r.native_trade_id.is_some()
                    || !r.fee.is_zero() || r.gross_quote.is_some()
                    || (r.kind == VenueReportKind::Rejected && !total.is_zero())
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    by_client.is_empty()
}

/// Narrow interface the Economic Core exposes to durable replay.
///
/// The implementation must be faithful to the live state transitions:
/// - `replay_event` applies exactly the event's economic effect (no I/O, no clock reads),
///   is idempotent for an identical already-applied event, and returns an error for a
///   conflicting duplicate or a transition that cannot be applied.
/// - `semantic_state_json` returns the deterministic economic state (the same document
///   used by `EconomicCore::to_state_json`), excluding ephemeral outbox/clock values.
/// - `open_client_order_ids` reports locally open orders so recovery can prove that every
///   one of them has an observing venue fact before `restore_complete` can be set.
/// - `reconcile_observed` installs observed native fills without fabricating orders and
///   returns the Economic Core reconciliation report.
pub trait RecoveryKernel {
    /// A reserved range can include orders missing from both local records
    /// and the trade tape. Local lookup coverage cannot establish absence.
    fn requires_reverse_inventory(&self) -> bool { false }
    fn closed_paper_range(&self) -> Option<&DomainEvent> { None }
    fn paper_range_terminals(&self, _records: &[VenueTerminalWitness]) -> bool { false }
    #[cfg(feature = "client-range-fixtures")]
    fn quarantine_unranged_spot(&mut self, _cut: &myrmeon_core::core::SpotInventoryScan,
                               _logical: &LogicalTime, _mono: &MonoTime) -> Result<bool> {
        Err(EconError::Unsupported("controlled Spot inventory"))
    }
    fn external_order_count(&self) -> usize { 0 }
    fn external_client_diagnostics(&self, doc: Json) -> Json { doc }
    /// Outstanding clients from the recorded close, independent of later
    /// STOP escalation. Older journals have no such handoff.
    fn shutdown_rescan(&self) -> Option<(myrmeon_core::ids::Mode, Vec<String>)> { None }
    fn prior_risk_cut(&self) -> Result<Json> { Ok(Json::Null) }
    /// Select the new writer generation only after the old prefix was verified and replayed.
    fn begin_recovery_epoch(&mut self, _epoch: u64) {}
    /// Native Service streams and venue cuts share the UTC time basis.
    /// Synthetic replay timelines may instead be relative.
    fn account_history_floor(&self, _durable_horizon: i64) -> i64 { 0 }
    fn reconcile_close_activation(&mut self, _report: &myrmeon_core::event::VenueReport,
                                  _logical: &LogicalTime, _mono: &MonoTime) -> Result<()> {
        Err(EconError::Unsupported("native close activation"))
    }
    /// Only independently verified, typed native observations can repair
    /// missing acceptances. Other kernels must explicitly support that proof.
    #[doc(hidden)]
    fn reconcile_native_open(&mut self, batch: &mut RecoveryOpenOrders<'_>, _logical: &LogicalTime, _mono: &MonoTime) {
        for row in &batch.report.orders {
            if row.state == RecoveryOrderState::Open {
                batch.refused.insert(row.client_order_id.clone(), "native OPEN proof unsupported by recovery kernel");
            }
        }
    }
    fn reconcile_terminal(&mut self, _record: &VenueTerminalWitness, _logical: &LogicalTime, _mono: &MonoTime) -> Result<()> {
        Err(EconError::Unsupported("terminal order witness"))
    }
    /// A versioned local tape must be consistent with this recovery domain
    /// before any of its executions can affect the real ledger.
    fn preflight_paper_tape(&self, _header: &Json, _trades: &[VenueTrade], _terminals: &[VenueTerminalWitness],
        _logical: &LogicalTime, _mono: &MonoTime) -> Result<()> {
        Err(EconError::Unsupported("simulator history preflight"))
    }
    /// Separate pre-apply proof for shared PAPER. A kernel that only exposes
    /// outstanding obligations cannot prove coverage of already closed orders.
    fn paper_terminal_coverage(&self, _records: &[VenueTerminalWitness]) -> bool { false }
    fn paper_unsent_coverage(&self, _epochs: &[DurableEpoch]) -> bool { false }
    fn paper_mixed_coverage(&self, _epochs: &[DurableEpoch], _records: &[VenueTerminalWitness]) -> bool { false }
    fn paper_settlement_witness(&self, _epochs: &[DurableEpoch]) -> Option<Json> { None }
    fn fee_confirmation_core(&self) -> Option<&EconomicCore> { None }
    fn reconcile_account(&mut self, _witness: &Json, _logical: &LogicalTime, _mono: &MonoTime) -> Result<Vec<String>> {
        Err(EconError::Unsupported("account witness"))
    }
    fn replay_event(&mut self, event: &DomainEvent) -> Result<()>;
    fn replay_batch(&mut self, events: &[&DomainEvent]) -> Result<()> {
        for event in events {
            self.replay_event(event).map_err(|error| EconError::InvalidInput(format!(
                "durable replay failed at epoch {} sequence {}: {error}", event.stream_epoch, event.sequence)))?;
        }
        Ok(())
    }
    fn semantic_state_json(&self) -> Json;
    fn capture_economic_image(&self) -> Result<Json> {
        Err(EconError::Unsupported("economic recovery image"))
    }
    fn install_economic_image(&mut self, _image: Json, _anchor: &RecoveryAnchor) -> Result<()> {
        Err(EconError::Unsupported("economic recovery image"))
    }
    fn current_stream_epoch(&self) -> Option<u64> { None }
    /// A fully attributed fill may still carry an unfunded debit or await projection.
    fn has_unresolved_settlement(&self) -> bool {
        false
    }
    fn open_client_order_ids(&self) -> Vec<String>;
    /// Locally outstanding orders that the native collector must cover. The
    /// generic default covers what a test kernel exposes; the real Core adds
    /// incomplete terminal fills, pending fills and remaining reservations.
    fn recovery_obligation_client_order_ids(&self) -> Vec<String> {
        self.open_client_order_ids()
    }
    /// Durable accepted orders that were not yet installed at the replayed
    /// prefix. They have no OrderEntry for the obligation walk to find.
    fn pending_recovery_installations(&self) -> usize {
        0
    }
    /// Prediction-claim redemption holds are economic responsibility too.
    fn pending_recovery_redemptions(&self) -> bool {
        false
    }
    /// Whether every pre-apply obligation is a native GTC order. Default false:
    /// a test or future kernel must opt in explicitly to the narrow lane.
    fn recovery_obligations_gtc_only(&self) -> bool {
        false
    }
    fn reconcile_observed(
        &mut self,
        observed: &ObservedVenueState,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<ReconcileReport>;
    /// Optional: identity of the last applied durable event. Recovery cross-checks it
    /// after replay when the kernel can report it (`EconomicCore::last_event_id`), which
    /// proves the replay landed exactly on the durable prefix.
    fn last_event_id(&self) -> Option<Digest> {
        None
    }
    /// Current absolute economic sequence of the kernel (`0` for a freshly constructed
    /// core). Recovery skips durable events at or below it and requires the first replayed
    /// event to be exactly `current_sequence() + 1`.
    fn current_sequence(&self) -> u64 {
        0
    }
}

/// Adapter for the trusted Economic Core (task-1 replay API).
///
/// This is the only place where the recovery driver touches the financial kernel. The
/// Economic Core's `replay_event` already provides idempotent, transactional,
/// live-equivalent transitions; `semantic_snapshot` is the deterministic state document
/// whose digest is `EconomicCore::semantic_digest()`.
impl RecoveryKernel for EconomicCore {
    fn requires_reverse_inventory(&self) -> bool { self.client_range_head().is_some() }
    fn closed_paper_range(&self) -> Option<&DomainEvent> {
        use myrmeon_core::ids::{Mode, Product};
        let scope = &self.config().descriptor;
        let row = self.client_range_head()?;
        (scope.mode == Mode::Paper && scope.product == Product::Spot
            && self.at_shutdown_boundary() && self.is_stopped()
            && row.stream_epoch == self.stream_epoch()
            && self.reserved_client_upper_bound() == row.payload.uint_field("end_exclusive").ok()
            && !self.client_range_pending()).then_some(row)
    }
    fn paper_range_terminals(&self, records: &[VenueTerminalWitness]) -> bool {
        if records.is_empty() {
            self.orders().next().is_none() && self.archived_order_count() == 0
                && self.accepted_receipts().all(|receipt| receipt.order_refs.is_empty())
        } else {
            self.paper_terminal_coverage(records)
        }
    }
    #[cfg(feature = "client-range-fixtures")]
    fn quarantine_unranged_spot(&mut self, cut: &myrmeon_core::core::SpotInventoryScan,
                               logical: &LogicalTime, mono: &MonoTime) -> Result<bool> {
        self.observe_unranged_spot_inventory(cut, logical, mono)
    }
    fn external_order_count(&self) -> usize { self.external_order_obligations().len() }
    fn external_client_diagnostics(&self, doc: Json) -> Json {
        external_client_hints::append(self, doc)
    }
    fn shutdown_rescan(&self) -> Option<(myrmeon_core::ids::Mode, Vec<String>)> {
        self.shutdown_handoff_clients().map(|ids| (self.config().descriptor.mode, ids))
    }
    // Taken before this boot installs any witness. A price-only interruption
    // cannot be disproved by replay of a flat cash balance at a later cut.
    fn prior_risk_cut(&self) -> Result<Json> {
        if !self.risk_states().any(|(k,_)| k.starts_with("loss/")) { return Ok(Json::Null); }
        let quote = &self.config().quote;
        let mut exposed = std::collections::BTreeSet::new();
        for (id, book) in self.ledger().strategies() {
            if book.assets.total_map()?.iter().any(|(a,q)| a != quote && !q.is_zero()) {
                exposed.insert(format!("strategy:{}", id.as_str()));
            }
        }
        for (id, _) in self.perp().open_positions() {
            exposed.insert(format!("strategy:{}", id.as_str()));
        }
        let mut any = !exposed.is_empty();
        for asset in self.ledger().accounted_assets() {
            if &asset != quote && !self.ledger().total(&asset)?.is_zero() { any = true; break; }
        }
        if any { exposed.insert("account".to_owned()); }
        Ok(Json::object().set("cut", Json::int(self.pnl_cut() as i64))
            .set("unverified_marks", Json::array(exposed.into_iter().map(Json::str).collect())))
    }
    fn begin_recovery_epoch(&mut self, epoch: u64) {
        self.set_stream_epoch(epoch);
    }

    fn account_history_floor(&self, durable_horizon: i64) -> i64 {
        if self.config().descriptor.mode.uses_native_venue() { durable_horizon } else { 0 }
    }

    fn reconcile_account(&mut self, witness: &Json, logical: &LogicalTime, mono: &MonoTime) -> Result<Vec<String>> {
        #[cfg(all(test, feature = "paper-fee-fixtures"))]
        if paper_first_adapter::enabled() {
            return paper_first_adapter::reconcile(self, witness, logical, mono).map(|_| Vec::new());
        }
        if self.split_paper_terminals().next().is_some() {
            return self.reconcile_split_paper_quotes(witness, logical, mono).map(|_| Vec::new());
        }
        self.reconcile_account_witness(witness, logical, mono)
    }

    fn reconcile_close_activation(&mut self, report: &myrmeon_core::event::VenueReport,
                                  logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        let order = self.order_by_client_id(&report.client_order_id)
            .ok_or(EconError::NotFound { what: "close activation parent" })?;
        if report.kind != VenueReportKind::Accepted || report.provenance != "binance:close-child"
            || report.venue != self.config().descriptor.venue || report.account != self.config().descriptor.account
            || report.time.timeline_id != logical.timeline_id || report.venue != order.venue
            || order.instrument != report.instrument || order.product != myrmeon_core::ids::Product::Perpetual
            || order.close_authority_ref.as_deref().is_none_or(|id| id.trim().is_empty())
            || order.native_order.as_ref().is_none_or(|terms| terms.close_position != Some(true))
            || order.venue_order_id.as_ref().is_some_and(|id| *id != report.venue_order_id)
            || !report.venue_order_id.starts_with("algo:") || !report.qty.is_positive()
            || !report.fee.is_zero() || report.native_trade_id.is_some() || report.gross_quote.is_some()
            || report.price != Price::ZERO || order.filled_qty > Cash::from(report.qty) {
            return Err(EconError::Conflict { what: "close activation authority or parent mismatch" });
        }
        if let Some(qty) = order.close_activation_qty {
            return if qty == Cash::from(report.qty) { Ok(()) }
                else { Err(EconError::Conflict { what: "close activation quantity changed" }) };
        }
        self.apply_report(report, logical, mono)
    }

    fn reconcile_native_open(&mut self, batch: &mut RecoveryOpenOrders<'_>, logical: &LogicalTime, mono: &MonoTime) {
        batch.install(self, logical, mono);
    }

    fn paper_unsent_coverage(&self, epochs: &[DurableEpoch]) -> bool {
        paper_unsent::covered(self, epochs, &[])
    }

    fn paper_mixed_coverage(&self, epochs: &[DurableEpoch], records: &[VenueTerminalWitness]) -> bool {
        !records.is_empty() && paper_unsent::covered(self, epochs, records)
    }

    fn paper_terminal_coverage(&self, records: &[VenueTerminalWitness]) -> bool {
        self.orders().count() == records.len() && paper_venue_terminals(
            self, records, self.accepted_receipts().flat_map(|receipt| &receipt.order_refs),
        )
    }

    fn preflight_paper_tape(&self, header: &Json, trades: &[VenueTrade], terminals: &[VenueTerminalWitness],
        logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        let scope = &self.config().descriptor;
        if logical.timeline_id != *self.timeline()
            || header.str_field("account")? != scope.account.as_str()
            || header.str_field("venue")? != scope.venue.as_str()
            || header.str_field("instrument")? != scope.instrument.as_str()
            || header.str_field("product")? != scope.product.as_str()
            || terminals.iter().any(|t| t.report.time.timeline_id != *self.timeline())
        {
            return Err(EconError::Conflict { what: "terminal witness is outside the account scope" });
        }
        // A cumulative mismatch or a changed order identity can surface
        // only after applying the trades. Discard the entire shadow.
        if !terminals.is_empty() {
            let mut image = self.clone();
            let observed = ObservedVenueState { trades: trades.to_vec(), open_client_order_ids: Vec::new() };
            image.reconcile_observed(&observed, logical, mono)?;
            for terminal in terminals {
                image.reconcile_terminal(terminal, logical, mono)?;
            }
        }
        Ok(())
    }

    fn reconcile_terminal(&mut self, record: &VenueTerminalWitness, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        let report = &record.report;
        let descriptor = &self.config().descriptor;
        if descriptor.account != report.account || descriptor.venue != report.venue
            || descriptor.product != record.product || self.instrument_base(&report.instrument).is_none()
            || report.time.timeline_id != *self.timeline() || logical.timeline_id != *self.timeline()
            || matches!(report.kind, VenueReportKind::Canceled | VenueReportKind::Expired
                | VenueReportKind::Rejected | VenueReportKind::FilledCumulative)
                && (report.qty != record.cumulative_qty || !report.fee.is_zero()
                    || report.gross_quote.is_some() || report.native_trade_id.is_some())
        {
            return Err(EconError::Conflict { what: "terminal witness is outside the account scope" });
        }
        self.ensure_historical_client(&report.client_order_id, logical, mono)?;
        let order = self.order_by_client_id(&report.client_order_id).ok_or(EconError::NotFound { what: "terminal witness order mapping" })?;
        if order.product != record.product || order.venue != report.venue || order.instrument != report.instrument
            || self.config().descriptor.account != report.account
            || order.venue_order_id.as_ref().is_some_and(|id| *id != report.venue_order_id)
            || order.filled_qty != Cash::from(record.cumulative_qty) {
            return Err(EconError::Conflict { what: "terminal witness identity or cumulative fill differs" });
        }
        let expected = match report.kind {
            VenueReportKind::Filled | VenueReportKind::FilledCumulative => myrmeon_core::oms::OrderState::Filled,
            VenueReportKind::Canceled => myrmeon_core::oms::OrderState::Canceled,
            VenueReportKind::Expired => myrmeon_core::oms::OrderState::Expired,
            VenueReportKind::Rejected => myrmeon_core::oms::OrderState::Rejected,
            _ => return Err(EconError::Unsupported("witness lacks a terminal order state")),
        };
        if self.terminal_disputed(&order.id) {
            return Err(EconError::Conflict { what: "previously disputed terminal remains restricted" });
        }
        if order.state.is_terminal() && (order.state != expected
            || order.terminal_cumulative_qty.is_some_and(|total| total != Cash::from(record.cumulative_qty)))
        {
            return Err(EconError::Conflict { what: "terminal reason or cumulative quantity changed" });
        }
        let mut terminal = report.clone();
        // A signed zero-execution rejection has a fixed proof tag and
        // display category. Prefixing it would lose both during recovery.
        if terminal.kind != VenueReportKind::Rejected {
            terminal.provenance = format!("recovery-terminal:{}", report.provenance);
        }
        if report.kind == VenueReportKind::Filled && order.product == myrmeon_core::ids::Product::Spot
            && order.buy_budget.is_some()
        {
            return self.complete_recovered_quote_buy(&terminal, record.cumulative_qty, logical, mono);
        }
        if order.state == expected && order.terminal_fills_complete() { return Ok(()); }
        self.apply_report(&terminal, logical, mono)?;
        Ok(())
    }

    fn fee_confirmation_core(&self) -> Option<&EconomicCore> { Some(self) }

    fn paper_settlement_witness(&self, epochs: &[DurableEpoch]) -> Option<Json> {
        paper_settlement::witness(self, epochs)
    }

    fn replay_event(&mut self, event: &DomainEvent) -> Result<()> {
        EconomicCore::replay_event(self, event).map(|_| ())
    }

    fn replay_batch(&mut self, events: &[&DomainEvent]) -> Result<()> {
        EconomicCore::replay_batch_atomic(self, events)
    }

    fn has_unresolved_settlement(&self) -> bool {
        EconomicCore::has_unresolved_settlement(self)
    }

    fn semantic_state_json(&self) -> Json {
        EconomicCore::semantic_snapshot(self)
    }
    fn capture_economic_image(&self) -> Result<Json> { self.recovery_image() }
    fn current_stream_epoch(&self) -> Option<u64> { Some(self.stream_epoch()) }
    fn install_economic_image(&mut self, image: Json, anchor: &RecoveryAnchor) -> Result<()> {
        let candidate = EconomicCore::from_recovery_image(image)?;
        if candidate.seq() != anchor.sequence || candidate.last_event_id() != Some(anchor.event_id)
            || candidate.stream_epoch() != anchor.epoch {
            return Err(EconError::Conflict { what: "economic image does not match verified Journal anchor" });
        }
        *self = candidate;
        Ok(())
    }

    fn open_client_order_ids(&self) -> Vec<String> {
        self.orders()
            .filter(|(_, order)| order.is_open())
            .map(|(_, order)| order.client_order_id.as_str().to_string())
            .collect()
    }

    fn recovery_obligation_client_order_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .recovery_obligations()
            .map(|order| order.client_order_id.as_str().to_string())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    fn pending_recovery_installations(&self) -> usize {
        self.pending_installations()
    }

    fn pending_recovery_redemptions(&self) -> bool {
        self.has_pending_prediction_redemptions()
    }

    fn recovery_obligations_gtc_only(&self) -> bool {
        self.recovery_obligations()
            .all(|order| {
                order
                    .native_order
                    .as_ref()
                    .is_some_and(|terms| terms.order_type == "GTC")
            })
    }

    fn reconcile_observed(
        &mut self,
        observed: &ObservedVenueState,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<ReconcileReport> {
        EconomicCore::reconcile(self, observed, logical, mono)
    }

    fn last_event_id(&self) -> Option<Digest> {
        EconomicCore::last_event_id(self)
    }

    fn current_sequence(&self) -> u64 {
        EconomicCore::seq(self)
    }
}

/// Recovery configuration: the journal's PostgreSQL block, the stable stream identity,
/// the independent venue tape and the run clocks. Deliberately separate from
/// `ServiceConfig`, because PostgreSQL credentials belong to the Journal boundary.
#[derive(Debug, Clone)]
pub struct RecoveryConfig {
    pub pg: PgConfig,
    pub stream_id: String,
    /// Inclusive upper bound on the epoch to read (`None` = every durable epoch).
    /// `restore_economic_state` scopes this to `current_epoch - 1`.
    pub replay_through_epoch: Option<u64>,
    /// Independent venue trade tape. Required for a complete restore of a restarted
    /// service; `None` keeps the domain blocked.
    pub venue_tape: Option<PathBuf>,
    pub timeline: String,
    pub boot_file: PathBuf,
    pub max_events: usize,
}

impl RecoveryConfig {
    pub fn load(path: &Path) -> Result<RecoveryConfig> {
        let value = jsonutil::load(path)?;
        RecoveryConfig::from_json(&value)
    }

    pub fn from_json(value: &Json) -> Result<RecoveryConfig> {
        let pg = jsonutil::object(value, "pg")?;
        let port = jsonutil::int(pg, "port")?;
        if !(1..=65535).contains(&port) {
            return Err(EconError::InvalidInput(format!(
                "recovery pg port out of range: {port}"
            )));
        }
        let connect_timeout_ms = jsonutil::opt_int(value, "connect_timeout_ms")?
            .unwrap_or(5_000)
            .max(1) as u64;
        Ok(RecoveryConfig {
            pg: PgConfig {
                host: jsonutil::string(pg, "host")?,
                port: port as u16,
                user: jsonutil::string(pg, "user")?,
                password: jsonutil::opt_string(pg, "password")?.unwrap_or_default(),
                database: jsonutil::string(pg, "database")?,
                application_name: "myrmeon-c-recovery".into(),
                connect_timeout_ms,
            },
            stream_id: jsonutil::string(value, "stream_id")?,
            replay_through_epoch: jsonutil::opt_int(value, "replay_through_epoch")?
                .map(|epoch| epoch as u64),
            venue_tape: jsonutil::opt_string(value, "venue_tape")?.map(PathBuf::from),
            timeline: jsonutil::string(value, "timeline")?,
            boot_file: PathBuf::from(jsonutil::string(value, "boot_file")?),
            max_events: jsonutil::opt_int(value, "max_events")?
                .unwrap_or(DEFAULT_MAX_REPLAY_EVENTS as i64)
                .max(1) as usize,
        })
    }

    /// The Journal's stable stream identity for a risk domain is `domain:<risk_domain>`.
    pub fn stream_id_for_risk_domain(risk_domain: &str) -> String {
        format!("domain:{risk_domain}")
    }
}

/// Identity-index coverage proof accepted by the additive restore gate (contract §06b/§07a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityCoverageProof {
    pub schema: String,
    pub stream_id: String,
    pub index_version: u32,
    pub generation: u64,
    pub coverage_epoch: u64,
    pub coverage_sequence: u64,
    pub coverage_event_id: Digest,
    pub coverage_chain: Digest,
    pub row_ordinal: u64,
    pub journal_head_sequence: u64,
    pub journal_head_event_id: Digest,
}

/// Additive 06b restore gate: verify the durable identity-index coverage is exactly the
/// verified Journal head before an economic restore is installed/continued.
///
/// The additive index is default-disabled, so this gate is only invoked once the Journal
/// has been switched to `identity_index.enabled = true`, the additive schema applied and
/// the existing streams backfilled (`journal::rebuild_identity_index`). Missing, corrupt,
/// stale or version-mismatched coverage fails closed with a stable `IDENTITY_INDEX_*`
/// reason code and no economic state is mutated here. The legacy full-replay path without
/// the index remains unchanged (that is the disabled default).
pub fn verify_identity_index_for_restore(
    config: &RecoveryConfig,
    required_version: u32,
) -> Result<IdentityCoverageProof> {
    let mut pg = PgConnection::connect(&config.pg).map_err(|error| {
        EconError::InvalidInput(format!(
            "IDENTITY_INDEX_UNAVAILABLE: recovery identity gate connect failed: {error}"
        ))
    })?;
    let identity = crate::journal::IdentityIndexConfig {
        enabled: true,
        required_version,
    };
    let coverage =
        crate::journal::identity_coverage_for_restore(&mut pg, &identity, &config.stream_id)?;
    parse_identity_coverage_proof(&coverage, &config.stream_id)
}

fn parse_identity_coverage_proof(
    coverage: &Json,
    stream_id: &str,
) -> Result<IdentityCoverageProof> {
    let corrupt = || {
        EconError::InvalidInput(format!(
            "IDENTITY_INDEX_CORRUPT: stream {stream_id} identity coverage proof"
        ))
    };
    if coverage.str_field("schema").map_err(|_| corrupt())?
        != crate::journal::IDENTITY_INDEX_SCHEMA
    {
        return Err(EconError::InvalidInput(
            "IDENTITY_INDEX_VERSION_MISMATCH: unsupported identity coverage schema".into(),
        ));
    }
    if coverage.str_field("stream_id").map_err(|_| corrupt())? != stream_id {
        return Err(corrupt());
    }
    Ok(IdentityCoverageProof {
        schema: crate::journal::IDENTITY_INDEX_SCHEMA.to_string(),
        stream_id: stream_id.to_string(),
        index_version: coverage.uint_field("index_version").map_err(|_| corrupt())?,
        generation: coverage.uint_field("generation").map_err(|_| corrupt())?,
        coverage_epoch: coverage.uint_field("coverage_epoch").map_err(|_| corrupt())?,
        coverage_sequence: coverage
            .uint_field("coverage_sequence")
            .map_err(|_| corrupt())?,
        coverage_event_id: Digest::parse_hex(
            coverage.str_field("coverage_event_id").map_err(|_| corrupt())?,
        )?,
        coverage_chain: Digest::parse_hex(
            coverage.str_field("coverage_chain").map_err(|_| corrupt())?,
        )?,
        row_ordinal: coverage.uint_field("row_ordinal").map_err(|_| corrupt())?,
        journal_head_sequence: coverage
            .uint_field("journal_head_sequence")
            .map_err(|_| corrupt())?,
        journal_head_event_id: Digest::parse_hex(
            coverage
                .str_field("journal_head_event_id")
                .map_err(|_| corrupt())?,
        )?,
    })
}

/// One replayed durable epoch: the watermark row plus the verified contiguous events.
///
/// R02: `durable_prefix` is the ABSOLUTE durable prefix of the stream at the end of this
/// epoch (e.g. epoch 1 may end at 3, epoch 2 at 6), and the events carry absolute
/// sequences continuing from the prior epoch's prefix. Epoch 1 starts at sequence 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableEpoch {
    pub epoch: u64,
    pub durable_prefix: u64,
    pub durable_digest: Digest,
    pub events: Vec<DomainEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReplayOutcome {
    pub replayed_epochs: Vec<u64>,
    /// Events actually replayed into the kernel.
    pub events: usize,
    /// Events at/below the kernel's pre-existing sequence, already applied and skipped.
    pub skipped_events: usize,
    /// Absolute sequence the kernel state now ends at.
    pub last_sequence: u64,
    pub last_event_id: Digest,
    /// `Digest::of_json(kernel.semantic_state_json())` after replay.
    pub semantic_digest: Digest,
}

/// Result of checking the independent venue tape against the replayed state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReconciliationOutcome {
    /// False when no tape was configured: completion can never be claimed then.
    pub attempted: bool,
    pub tape_records: usize,
    pub observed_trades: usize,
    pub installed_fills: Vec<String>,
    pub unresolved_fills: Vec<String>,
    pub unknown_open_orders: Vec<String>,
    pub unattributable_trades: Vec<String>,
    /// The Economic Core's own send gate after reconciliation (diagnostic only: a
    /// restarted core is intentionally stopped, so this is not the restore gate).
    pub core_can_send: bool,
    /// Requires checked evidence, no pending order installation and no
    /// unresolved settlement, unknown order or unattributable trade.
    pub complete: bool,
}

impl ReconciliationOutcome {
    fn not_attempted() -> ReconciliationOutcome {
        ReconciliationOutcome::default()
    }
}

/// Final recovery decision handed to the Trading Service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryOutcome {
    /// Only `true` after the full durable prefix replayed and reconciliation completed.
    pub restore_complete: bool,
    pub reason: String,
    pub durable_prefix: u64,
    pub durable_digest: Digest,
    pub replay: ReplayOutcome,
    pub reconciliation: ReconciliationOutcome,
    pub diagnostics: Json,
}

impl RecoveryOutcome {
    fn blocked(reason: &str, replay: ReplayOutcome, reconciliation: ReconciliationOutcome) -> RecoveryOutcome {
        RecoveryOutcome {
            restore_complete: false,
            reason: reason.to_string(),
            durable_prefix: 0,
            durable_digest: Digest::ZERO,
            replay,
            reconciliation,
            diagnostics: Json::object()
                .set("status", Json::str("BLOCKED"))
                .set("reason", Json::str(reason)),
        }
    }

    /// Extracted only from the current in-memory reconciliation, never from
    /// the published file. A point lookup cannot supersede a batch conflict.
    pub(crate) fn monitor_quarantine(&self) -> Result<BTreeSet<String>> {
        let Some(rows) = self.diagnostics.get("monitor_quarantine") else {
            return Ok(BTreeSet::new());
        };
        let bad = || EconError::Unsupported("invalid recovery monitor quarantine");
        rows.as_array().ok_or_else(bad)?.iter()
            .map(|id| id.as_str().map(str::to_owned).ok_or_else(bad)).collect()
    }

    /// Distinct assessment of Myrmeon's own outstanding liability evidence.
    ///
    /// This is intentionally separate from `restore_complete` and from the legacy
    /// whole-account proof: it is only true after a typed native recovery report
    /// covered every local obligation, or when the strict full-proof restore
    /// already completed without pending installs/redemption holds. Callers
    /// still decide whether their account lane is allowed to rely on this
    /// narrower result and must separately gate resources.
    pub(crate) fn liability_recovered(&self) -> bool {
        self.diagnostics
            .get("liability_recovered")
            .and_then(Json::as_bool)
            .unwrap_or(false)
    }

    /// Whether this restart qualifies for the narrow managed personal-GTC
    /// recovery path. This is deliberately stronger than `liability_recovered`:
    /// it is false for a strict full-proof completion (the normal branch handles
    /// that), for historical whole-account obligations, for pre-apply non-GTC
    /// obligations, and whenever accepted orders or redemption holds were left
    /// pending before reconciliation. The Service must still apply its own
    /// static venue/account/credential policy gates.
    pub(crate) fn narrow_personal_recovery_eligible(&self) -> bool {
        self.diagnostics
            .get("narrow_personal_recovery_eligible")
            .and_then(Json::as_bool)
            .unwrap_or(false)
    }
}

// -----------------------------------------------------------------------------------
// PostgreSQL read path (read-only; the Journal remains the only writer)
// -----------------------------------------------------------------------------------

fn row_text<'a>(row: &'a [Option<String>], index: usize, what: &str) -> Result<&'a str> {
    row.get(index)
        .and_then(|value| value.as_ref())
        .map(|value| value.as_str())
        .ok_or_else(|| EconError::InvalidJson(format!("recovery missing {what} column {index}")))
}

fn row_u64(row: &[Option<String>], index: usize, what: &str) -> Result<u64> {
    let text = row_text(row, index, what)?;
    text.parse::<u64>()
        .map_err(|_| EconError::InvalidJson(format!("recovery invalid {what}: {text}")))
}

/// Read every committed durable epoch for `stream_id` (read-only), concatenating the
/// absolute durable prefix across runtime generations (R02).
///
/// The per-`(stream, epoch)` watermark holds the ABSOLUTE durable prefix, not a per-epoch
/// `1..N` value. Epochs are read in ascending order: the first durable epoch starts at
/// sequence 1, every later epoch must start exactly at the previous epoch's
/// `durable_prefix + 1`. An epoch can repeat the prior prefix and digest before it
/// makes any events durable.
/// Each event's sequence, epoch, stored `event_id`/`event_type`, domain identity and the
/// final `event_id` (equal to `durable_digest`) are verified. A gap, digest mismatch or
/// prefix regression is a hard error: the durable prefix is only replayed when it
/// verifies exactly.
pub fn load_durable_epochs(
    pg: &mut PgConnection,
    stream_id: &str,
    replay_through_epoch: Option<u64>,
    max_events: usize,
) -> Result<Vec<DurableEpoch>> {
    load_durable_epochs_after(pg, stream_id, replay_through_epoch, max_events, None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryAnchor {
    pub epoch: u64,
    pub sequence: u64,
    pub event_id: Digest,
}

#[cfg(all(test, feature = "capital-controlled-fixtures"))]
std::thread_local! {
    // Only the calling test reader waits. The real Journal writer and other readers run normally.
    pub(crate) static AFTER_WATERMARK: std::cell::Cell<Option<Box<dyn FnOnce(&mut PgConnection, &str)>>> =
        const { std::cell::Cell::new(None) };
}

/// Verify the checkpoint's own stored event, all epoch watermark transitions and
/// every event after the checkpoint. The pre-checkpoint state must already be trusted.
/// This intentionally does NOT re-read all pre-checkpoint event bodies.
fn load_durable_epochs_after(
    pg: &mut PgConnection, stream_id: &str, replay_through_epoch: Option<u64>,
    max_events: usize, anchor: Option<RecoveryAnchor>,
) -> Result<Vec<DurableEpoch>> {
    if stream_id.is_empty() {
        return Err(EconError::InvalidInput("recovery stream_id is empty".into()));
    }
    if anchor.is_some_and(|a| a.sequence == 0 || a.epoch == 0) {
        return Err(EconError::Conflict { what: "invalid economic checkpoint anchor" });
    }
    let mut anchor_verified = anchor.is_none();
    let watermark_sql = format!(
        "SELECT epoch, durable_prefix, durable_digest FROM {}.journal_streams WHERE stream_id = {} ORDER BY epoch",
        JOURNAL_SCHEMA,
        pg::quote_literal(stream_id)
    );
    let watermark_rows = match pg.simple_query(&watermark_sql) {
        Ok(rows) => rows,
        // A pristine database (no candidate schema yet) has no durable prefix at all;
        // recovery reports that as BLOCKED rather than inventing one.
        Err(PgError::Server { code, .. }) if code == "42P01" || code == "3F000" => {
            if anchor.is_some() { return Err(EconError::Conflict { what: "economic checkpoint Journal absent" }); }
            return Ok(Vec::new())
        }
        Err(error) => {
            return Err(EconError::InvalidInput(format!(
                "recovery watermark read failed: {error}"
            )))
        }
    };
    #[cfg(all(test, feature = "capital-controlled-fixtures"))]
    if let Some(pause) = AFTER_WATERMARK.take() {
        pause(pg, &watermark_sql);
    }
    let mut epochs = Vec::new();
    let mut total_events = 0usize;
    let mut durable_so_far = 0u64;
    let mut digest_so_far = Digest::ZERO;
    for row in watermark_rows {
        let epoch = row_u64(&row, 0, "epoch")?;
        if let Some(limit) = replay_through_epoch {
            if epoch > limit {
                continue;
            }
        }
        let durable_prefix = row_u64(&row, 1, "durable_prefix")?;
        let durable_digest = Digest::parse_hex(row_text(&row, 2, "durable_digest")?)?;
        if durable_prefix < durable_so_far {
            return Err(EconError::Conflict {
                what: "durable prefix regressed across runtime epochs",
            });
        }
        if durable_prefix == durable_so_far {
            if durable_digest != digest_so_far {
                return Err(EconError::Conflict {
                    what: "durable digest changed without advancing the prefix",
                });
            }
            // A writer can persist the inherited watermark when switching epoch,
            // before it makes its first new event durable.
            if durable_prefix > 0 && anchor_verified {
                epochs.push(DurableEpoch {
                    epoch,
                    durable_prefix,
                    durable_digest,
                    events: Vec::new(),
                });
            }
            continue;
        }
        let mut first_sequence = durable_so_far + 1;
        if let Some(a) = anchor.filter(|_| !anchor_verified) {
            if durable_prefix < a.sequence {
                durable_so_far = durable_prefix;
                digest_so_far = durable_digest;
                continue;
            }
            if epoch != a.epoch || a.sequence < first_sequence {
                return Err(EconError::Conflict { what: "economic checkpoint anchor epoch/sequence mismatch" });
            }
            // Use the same full event-envelope validation as normal recovery.
            load_epoch_events(pg, stream_id, epoch, a.sequence, a.sequence, a.event_id)?;
            if durable_prefix == a.sequence && durable_digest != a.event_id {
                return Err(EconError::Conflict { what: "economic checkpoint anchor watermark mismatch" });
            }
            // Synthetic empty epoch represents the verified already-applied boundary.
            // Do not append a duplicate epoch when its tail also contains events.
            anchor_verified = true;
            if durable_prefix == a.sequence {
                epochs.push(DurableEpoch { epoch, durable_prefix, durable_digest, events: Vec::new() });
                durable_so_far = durable_prefix;
                digest_so_far = durable_digest;
                continue;
            }
            first_sequence = a.sequence.checked_add(1).ok_or(EconError::Overflow("checkpoint tail start"))?;
        }
        let count = usize::try_from(durable_prefix - first_sequence + 1)
            .map_err(|_| EconError::Overflow("recovery event count"))?;
        if total_events.saturating_add(count) > max_events {
            return Err(EconError::LimitExceeded {
                rule: "recovery_event_capacity",
                limit: max_events.to_string(),
                observed: total_events.saturating_add(count).to_string(),
            });
        }
        let events = load_epoch_events(
            pg,
            stream_id,
            epoch,
            first_sequence,
            durable_prefix,
            durable_digest,
        )?;
        total_events += events.len();
        durable_so_far = durable_prefix;
        digest_so_far = durable_digest;
        epochs.push(DurableEpoch {
            epoch,
            durable_prefix,
            durable_digest,
            events,
        });
    }
    if !anchor_verified {
        return Err(EconError::Conflict { what: "economic checkpoint anchor not found in durable history" });
    }
    Ok(epochs)
}

// A sequence-one quarantine is valid only after a proven empty writer epoch.
// For replay, include all rows before the first event, even non-durable ones.
// On startup inspect the whole stream, so a newer writer also invalidates zero.
pub(crate) fn verified_empty_spot_stream(
    pg: &mut PgConnection, stream: &str, epoch: u64, replay: bool,
) -> Result<bool> {
    if epoch == 0 || epoch > i64::MAX as u64 { return Ok(false); }
    let id = pg::quote_literal(stream);
    let scope = if replay { format!("AND epoch <= {epoch}") } else { String::new() };
    let rows = pg.simple_query(&format!(
        "SELECT CASE WHEN MAX(epoch) = {epoch} AND MIN(epoch) > 0
         AND bool_and(durable_prefix = 0 AND durable_digest = repeat('0',64))
         AND NOT EXISTS (SELECT 1 FROM {JOURNAL_SCHEMA}.journal_events WHERE stream_id = {id} {scope})
         THEN 1 ELSE 0 END FROM {JOURNAL_SCHEMA}.journal_streams WHERE stream_id = {id} {scope}"
    )).map_err(|_| EconError::Conflict { what: "unverified empty Spot Journal prefix" })?;
    Ok(rows.len() == 1 && rows[0].first().and_then(Option::as_deref) == Some("1"))
}

fn load_epoch_events(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    first_sequence: u64,
    durable_prefix: u64,
    durable_digest: Digest,
) -> Result<Vec<DomainEvent>> {
    let mut events = Vec::new();
    visit_epoch_event_pages(
        pg, stream_id, epoch, first_sequence, durable_prefix, durable_digest,
        |_, page| { events.extend(page); Ok(()) },
    )?;
    Ok(events)
}

/// Visit validated PG pages in absolute sequence order. Consumers that mutate state
/// must stage it privately or hold a transaction until the final watermark verifies.
pub(crate) fn visit_epoch_event_pages(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    first_sequence: u64,
    durable_prefix: u64,
    durable_digest: Digest,
    mut visit: impl FnMut(&mut PgConnection, Vec<DomainEvent>) -> Result<()>,
) -> Result<()> {
    visit_epoch_event_pages_until(pg, stream_id, epoch, first_sequence, durable_prefix, durable_digest,
        |pg, events| { visit(pg, events)?; Ok(true) })
}

/// A background consumer can stop after a validated page, before fetching another.
pub(crate) fn visit_epoch_event_pages_until(
    pg: &mut PgConnection, stream_id: &str, epoch: u64, first_sequence: u64,
    durable_prefix: u64, durable_digest: Digest,
    mut visit: impl FnMut(&mut PgConnection, Vec<DomainEvent>) -> Result<bool>,
) -> Result<()> {
    if first_sequence == 0 || first_sequence > durable_prefix {
        return Err(EconError::Conflict { what: "invalid Journal page range" });
    }
    let expected_domain = stream_id.strip_prefix("domain:");
    let mut page_first = first_sequence;
    const PAGE_ROWS: u64 = 1024;
    loop {
        let page_last = page_first.saturating_add(PAGE_ROWS - 1).min(durable_prefix);
        let sql = format!(
            "SELECT sequence, event_id, event_type, payload::text, logical_run, auth_generation, financial_revision FROM {}.journal_events \
             WHERE stream_id = {} AND epoch = {} AND sequence >= {} AND sequence <= {} ORDER BY sequence",
            JOURNAL_SCHEMA,
            pg::quote_literal(stream_id),
            epoch,
            page_first,
            page_last
        );
        let rows = pg
            .simple_query_bounded(&sql, QueryBudget::RECOVERY_PAGE)
            .map_err(|error| EconError::InvalidInput(format!("recovery event read failed: {error}")))?;
        let expected_rows = page_last - page_first + 1;
        if rows.len() as u64 != expected_rows {
            return Err(EconError::InvalidInput(format!(
                "durable prefix gap for stream {stream_id} epoch {epoch}: expected {} stored rows (absolute sequences {}..={}), found {}",
                expected_rows, page_first, page_last, rows.len()
            )));
        }
        let mut events = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            let expected_sequence = page_first + index as u64;
            let sequence = row_u64(row, 0, "sequence")?;
            if sequence != expected_sequence {
                return Err(EconError::InvalidInput(format!(
                    "durable prefix gap for stream {stream_id} epoch {epoch}: expected absolute sequence {expected_sequence}, found {sequence}"
                )));
            }
            let stored_event_id = Digest::parse_hex(row_text(row, 1, "event_id")?)?;
            let stored_event_type = row_text(row, 2, "event_type")?;
            let payload_text = row_text(row, 3, "payload")?;
            let payload = Json::parse(payload_text).map_err(|error| {
                EconError::InvalidJson(format!(
                    "journal payload is not canonical JSON at epoch {epoch} sequence {sequence}: {error}"
                ))
            })?;
            let event = DomainEvent::from_json(&payload).map_err(|error| {
                EconError::InvalidInput(format!(
                    "journal event does not verify at epoch {epoch} sequence {sequence}: {error}"
                ))
            })?;
            if event.sequence != expected_sequence {
                return Err(EconError::InvalidInput(format!(
                    "journal event sequence mismatch: column {sequence}, payload {}",
                    event.sequence
                )));
            }
            if event.stream_epoch != epoch {
                return Err(EconError::InvalidInput(format!(
                    "journal event epoch mismatch: row {epoch}, payload {}",
                    event.stream_epoch
                )));
            }
            if event.event_id != stored_event_id {
                return Err(EconError::InvalidInput(format!(
                    "journal event_id mismatch at epoch {epoch} sequence {sequence}"
                )));
            }
            if event.event_type.as_str() != stored_event_type {
                return Err(EconError::InvalidInput(format!(
                    "journal event_type mismatch at epoch {epoch} sequence {sequence}"
                )));
            }
            if event.sequence == 1 && event.payload.str_field("schema") == Ok("myrmeon-spot-unranged-inventory/3")
                && (epoch < 2 || event.payload.uint_field::<u64>("previous_writer_epoch")? != epoch - 1
                    || !verified_empty_spot_stream(pg, stream_id, epoch - 1, true)?) {
                return Err(EconError::Conflict { what: "missing empty Spot predecessor" });
            }
            if event.payload_digest != Digest::of_json(&event.payload)
                || event.logical_run.as_str() != row_text(row, 4, "logical_run")?
                || event.auth_generation != row_u64(row, 5, "auth_generation")?
                || event.financial_revision != row_u64(row, 6, "financial_revision")?
            {
                return Err(EconError::Conflict {
                    what: "durable journal event payload or execution context mismatch",
                });
            }
            if let Some(domain) = expected_domain {
                if event.domain_id.as_str() != domain {
                    return Err(EconError::InvalidInput(format!(
                        "journal event domain mismatch at epoch {epoch} sequence {sequence}: expected {domain}, found {}",
                        event.domain_id.as_str()
                    )));
                }
            }
            events.push(event);
        }
        drop(rows);
        if page_last == durable_prefix {
            let last_event_id = events.last().expect("nonempty verified page").event_id;
            if last_event_id != durable_digest {
                return Err(EconError::InvalidInput(format!(
                    "durable digest mismatch for stream {stream_id} epoch {epoch}: watermark {}, last event {}",
                    durable_digest.hex(), last_event_id.hex()
                )));
            }
        }
        if !visit(pg, events)? || page_last == durable_prefix {
            return Ok(());
        }
        page_first = page_last.checked_add(1).ok_or(EconError::Overflow("recovery page sequence"))?;
    }
}

// -----------------------------------------------------------------------------------
// Deterministic replay
// -----------------------------------------------------------------------------------

/// Replay verified durable epochs through the kernel in absolute durable order (R02).
///
/// The durable prefix is one continuous absolute sequence across runtime epochs. The
/// kernel's current sequence is the already-applied boundary: events at or below it are
/// skipped (already represented by a restored snapshot or a partial replay), the first
/// replayed event must be exactly `current_sequence() + 1`, and every following event must
/// continue contiguously in absolute order. Identical duplicate events are offered to the
/// kernel's idempotent `replay_event`, so replaying the same captured set twice leaves the
/// state digest unchanged.
pub fn replay_durable_epochs<K: RecoveryKernel>(
    epochs: &[DurableEpoch],
    kernel: &mut K,
) -> Result<ReplayOutcome> {
    replay_durable_epochs_with(epochs, kernel, |kernel, tail| kernel.replay_batch(tail))
}

// History can inspect a verified tail during the same replay.
pub(crate) fn replay_durable_epochs_with<K: RecoveryKernel>(
    epochs: &[DurableEpoch],
    kernel: &mut K,
    apply: impl FnOnce(&mut K, &[&DomainEvent]) -> Result<()>,
) -> Result<ReplayOutcome> {
    let already_applied = kernel.current_sequence();
    let kernel_last_before = kernel.last_event_id();
    let mut expected_sequence = already_applied;
    let mut last_event_id = kernel_last_before.unwrap_or(Digest::ZERO);
    let mut last_skipped_id: Option<Digest> = None;
    let mut replayed_epochs = Vec::with_capacity(epochs.len());
    let mut events = 0usize;
    let mut tail: Vec<&DomainEvent> = Vec::new();
    let mut skipped_events = 0usize;
    let mut last_durable_sequence = already_applied;
    for epoch in epochs {
        // An epoch's verified events must end exactly at its absolute durable prefix.
        match epoch.events.last() {
            Some(last) if last.sequence == epoch.durable_prefix => {}
            Some(last) => {
                return Err(EconError::InvalidInput(format!(
                    "epoch {} declared absolute durable prefix {} but its last verified event is sequence {}",
                    epoch.epoch, epoch.durable_prefix, last.sequence
                )))
            }
            None if epoch.durable_prefix > last_durable_sequence => {
                return Err(EconError::InvalidInput(format!(
                    "epoch {} declared absolute durable prefix {} but carries no verified events",
                    epoch.epoch, epoch.durable_prefix
                )))
            }
            None => {}
        }
        for event in &epoch.events {
            if event.stream_epoch != epoch.epoch {
                return Err(EconError::InvalidInput(format!(
                    "durable replay epoch mismatch: event {} declares epoch {}, row epoch {}",
                    event.sequence, event.stream_epoch, epoch.epoch
                )));
            }
            if event.sequence <= already_applied {
                // Already applied by the restored snapshot/partial replay.
                skipped_events += 1;
                last_skipped_id = Some(event.event_id);
                continue;
            }
            let expected = expected_sequence
                .checked_add(1)
                .ok_or(EconError::Overflow("recovery sequence"))?;
            if event.sequence != expected {
                return Err(EconError::InvalidInput(format!(
                    "durable replay is not a globally contiguous absolute prefix: epoch {} sequence {} does not follow {} (the durable prefix would skip or repeat a sequence across epochs)",
                    epoch.epoch, event.sequence, expected_sequence
                )));
            }
            tail.push(event);
            expected_sequence = expected;
            last_event_id = event.event_id;
            events += 1;
        }
        last_durable_sequence = epoch.durable_prefix;
        replayed_epochs.push(epoch.epoch);
    }
    // The kernel must never be ahead of the durable authority.
    if already_applied > last_durable_sequence {
        return Err(EconError::Conflict {
            what: "kernel sequence is ahead of the durable prefix",
        });
    }
    if skipped_events > 0 {
        if kernel_last_before != last_skipped_id {
            return Err(EconError::InvalidInput(format!(
                "kernel last event does not match the durable prefix boundary: kernel {} vs durable {}",
                kernel_last_before.map(|digest| digest.hex()).unwrap_or_else(|| "none".into()),
                last_skipped_id.map(|digest| digest.hex()).unwrap_or_else(|| "none".into())
            )));
        }
    }
    // The entire prefix and restored boundary have been checked before mutation.
    // EconomicCore keeps a single rollback image for this verified tail.
    if expected_sequence != last_durable_sequence {
        return Err(EconError::Conflict { what: "replay did not reach the declared durable prefix" });
    }
    apply(kernel, &tail)?;
    if events == 0 {
        if already_applied != last_durable_sequence {
            return Err(EconError::Conflict {
                what: "kernel sequence is not on the durable prefix",
            });
        }
    } else if let Some(kernel_last) = kernel.last_event_id() {
        if kernel_last != last_event_id {
            return Err(EconError::InvalidInput(format!(
                "replay did not land on the durable prefix: kernel last event {} but durable last event {}",
                kernel_last.hex(),
                last_event_id.hex()
            )));
        }
    }
    let final_last_event_id = if events == 0 {
        kernel.last_event_id().unwrap_or(Digest::ZERO)
    } else {
        last_event_id
    };
    let semantic_digest = Digest::of_json(&kernel.semantic_state_json());
    Ok(ReplayOutcome {
        replayed_epochs,
        events,
        skipped_events,
        last_sequence: expected_sequence,
        last_event_id: final_last_event_id,
        semantic_digest,
    })
}

// -----------------------------------------------------------------------------------
// Independent venue-tape reconciliation
// -----------------------------------------------------------------------------------

/// Read the independent simulated-venue tape, verifying its durable digest chain.
/// A missing tape is an error: an empty/missing observation must never be treated as
/// proof that nothing happened at the venue.
pub fn read_venue_tape(path: &Path) -> Result<Vec<VenueTrade>> {
    if !path.exists() {
        return Err(EconError::NotFound {
            what: "independent venue trade tape",
        });
    }
    let records = DurableLog::read_verified(path).map_err(|error| {
        EconError::InvalidInput(format!("venue tape {}: {error}", path.display()))
    })?;
    decode_venue_tape(records)
}

fn decode_venue_tape(records: Vec<myrmeon_platform::durable::Record>) -> Result<Vec<VenueTrade>> {
    let mut trades = Vec::with_capacity(records.len());
    for record in records {
        let payload = &record.payload;
        if payload.get("claim_position_v1").is_some() {
            return Err(EconError::InvalidInput("Polygon position in simulated venue tape".into()));
        }
        trades.push(VenueTrade {
            claim_position: None,
            gross_quote: payload.get("gross_quote").map(|_|myrmeon_core::fixed::Cash::parse(payload.str_field("gross_quote")?)).transpose()?,
            instrument: payload
                .get("instrument")
                .map(|_| myrmeon_core::ids::InstrumentId::new(payload.str_field("instrument")?))
                .transpose()?,
            fee_asset: payload
                .get("fee_asset")
                .map(|_| myrmeon_core::ids::AssetId::new(payload.str_field("fee_asset")?))
                .transpose()?,
            venue_order_id: payload.str_field("venue_order_id")?.to_string(),
            client_order_id: payload.str_field("client_order_id")?.to_string(),
            native_trade_id: payload.str_field("native_trade_id")?.to_string(),
            side: Side::parse(payload.str_field("side")?)?,
            qty: Qty::parse(payload.str_field("qty")?)?,
            price: Price::parse(payload.str_field("price")?)?,
            fee: Cash::parse(payload.str_field("fee")?)?,
            at_ns: payload.int_field("at_ns")?,
        });
    }
    Ok(trades)
}

/// Reconcile observed trades until just after the kernel call. Adding "local but
/// not observed open" ids is deliberately done by the caller after any terminal
/// witnesses have been applied, so terminal witnesses do not turn open ids into
/// unknown ids and an explicit OPEN observation is not discarded.
fn reconcile_observed_raw<K: RecoveryKernel>(
    kernel: &mut K,
    trades: &[VenueTrade],
    observed_open_client_order_ids: &BTreeSet<String>,
    timeline: &TimelineId,
    boot: &str,
    logical_ns: i64,
    mono_ns: i64,
) -> Result<ReconciliationOutcome> {
    let observed = ObservedVenueState {
        trades: trades.to_vec(),
        open_client_order_ids: observed_open_client_order_ids.iter().cloned().collect(),
    };
    let visible = trades.iter().map(|trade| trade.at_ns).fold(logical_ns, i64::max);
    let logical = LogicalTime::new(timeline.clone(), visible);
    let mono = MonoTime::new(boot, mono_ns);
    let report = kernel.reconcile_observed(&observed, &logical, &mono)?;
    Ok(ReconciliationOutcome {
        attempted: true,
        tape_records: trades.len(),
        observed_trades: trades.len(),
        installed_fills: report.installed_fills,
        unresolved_fills: report.unresolved_fills,
        unknown_open_orders: report.unknown_open_orders,
        unattributable_trades: report.unattributable_trades,
        core_can_send: report.can_send,
        complete: false,
    })
}

/// Add every locally open order that has no explicit venue OPEN observation as
/// UNKNOWN. An id present in `observed_open` is known responsibility, not an
/// unknown; an observed-open id that the kernel does not recognize was already
/// put in `unknown_open_orders` by the Core.
fn add_unobserved_local_open<K: RecoveryKernel>(
    kernel: &K,
    observed_open: &BTreeSet<String>,
    outcome: &mut ReconciliationOutcome,
) {
    for client in kernel.open_client_order_ids() {
        if !observed_open.contains(&client) && !outcome.unknown_open_orders.contains(&client) {
            outcome.unknown_open_orders.push(client);
        }
    }
    outcome.unknown_open_orders.sort();
    outcome.unknown_open_orders.dedup();
    outcome.complete = outcome.attempted
        && kernel.pending_recovery_installations() == 0
        && !kernel.has_unresolved_settlement()
        && outcome.unresolved_fills.is_empty()
        && outcome.unknown_open_orders.is_empty()
        && outcome.unattributable_trades.is_empty();
}

/// Reconcile independent trade facts plus the venue's explicit set of open
/// client order ids. Locally open ids absent from that set remain UNKNOWN.
pub(crate) fn reconcile_observed_evidence<K: RecoveryKernel>(
    kernel: &mut K,
    trades: &[VenueTrade],
    observed_open_client_order_ids: &[String],
    timeline: &TimelineId,
    boot: &str,
    logical_ns: i64,
    mono_ns: i64,
) -> Result<ReconciliationOutcome> {
    // This convenience path has no typed order history or terminal witnesses.
    if kernel.shutdown_rescan().is_some() {
        return Err(EconError::Conflict { what: "SHUTDOWN_HANDOFF_RESCAN_REQUIRED" });
    }
    let observed_open: BTreeSet<String> = observed_open_client_order_ids.iter().cloned().collect();
    let mut outcome = reconcile_observed_raw(
        kernel,
        trades,
        &observed_open,
        timeline,
        boot,
        logical_ns,
        mono_ns,
    )?;
    add_unobserved_local_open(kernel, &observed_open, &mut outcome);
    Ok(outcome)
}

/// Reconcile an already-loaded independent trade tape against the replayed kernel.
pub fn reconcile_observed_trades<K: RecoveryKernel>(
    kernel: &mut K,
    trades: &[VenueTrade],
    timeline: &TimelineId,
    boot: &str,
    logical_ns: i64,
    mono_ns: i64,
) -> Result<ReconciliationOutcome> {
    // A plain trade tape has no explicit OPEN observation. Every local order
    // that remains open is therefore unproven UNKNOWN and keeps the domain
    // blocked. Native collectors use `reconcile_observed_evidence` with their
    // independently observed open ids instead.
    reconcile_observed_evidence(kernel, trades, &[], timeline, boot, logical_ns, mono_ns)
}

/// Convenience wrapper: read the tape file and reconcile it.
pub fn reconcile_venue_tape<K: RecoveryKernel>(
    kernel: &mut K,
    tape_path: &Path,
    timeline: &TimelineId,
    boot: &str,
    logical_ns: i64,
    mono_ns: i64,
) -> Result<ReconciliationOutcome> {
    let (records, terminals, header) = crate::venue::read_venue_history(tape_path)?;
    let trades = decode_venue_tape(records)?;
    if let Some(header) = header {
        let at = trades.iter().map(|trade| trade.at_ns).fold(logical_ns, i64::max);
        kernel.preflight_paper_tape(&header, &trades, &terminals,
            &LogicalTime::new(timeline.clone(), at), &MonoTime::new(boot, mono_ns))?;
    }
    reconcile_observed_trades(kernel, &trades, timeline, boot, logical_ns, mono_ns)
}

// -----------------------------------------------------------------------------------
// Restore orchestration
// -----------------------------------------------------------------------------------

/// Restore a restarted Trading Service from the Journal's durable prefix and gate on
/// independent venue reconciliation.
///
/// `restore_complete == true` only when:
/// - at least one durable epoch verified and every durable event replayed,
/// - every accepted order has its durable installation, and
/// - a configured independent venue tape was reconciled with no unresolved fill,
///   unattributable trade or unknown open order.
///
/// PostgreSQL being unavailable is an `Err` and touches only the read path: the durable
/// prefix is unchanged and the kernel is not offered a single event.
pub fn restore<K: RecoveryKernel>(
    config: &RecoveryConfig,
    kernel: &mut K,
) -> Result<RecoveryOutcome> {
    let boot = boot_namespace(&config.boot_file)
        .map_err(|error| EconError::InvalidInput(format!("recovery boot namespace: {error}")))?;
    restore_prefix(config, kernel, None, &AuthorityClockHandle::new(boot), RecoveryAccount::TradeTapeOnly, None, None, None)
}

/// A generic tape-reader has no account adapter. The Service supplies its actual lane authority.
#[derive(Clone, Copy)]
pub(crate) enum RecoveryAccount<'a> {
    TradeTapeOnly,
    ClosedLocalSimulator,
    LocalPaperRange(PaperRange),
    External(Option<WitnessFile<'a>>),
}

/// Supplied only by an exclusive local writer with the matching epoch record.
#[derive(Clone, Copy)]
pub(crate) struct PaperRange {
    pub(crate) opening: Digest,
    pub(crate) session: Digest,
    pub(crate) epoch: u64,
    pub(crate) start: u64,
    pub(crate) end: u64,
    // Original registrations are /1. A /2 extension also pins its exact ACK.
    pub(crate) receipt: Option<(u64, Digest)>,
}

impl PaperRange {
    pub(crate) fn matches(self, event: &DomainEvent) -> bool {
        let schema = match self.receipt {
            None => "myrmeon-client-range/1",
            Some((sequence, id)) if event.sequence == sequence && event.event_id == id => {
                "myrmeon-client-range/2"
            }
            Some(_) => return false,
        };
        event.event_type == myrmeon_core::event::DomainEventType::ClientRangeReserved
            && event.payload.str_field("schema") == Ok(schema)
            && event.stream_epoch == self.epoch
            && event.payload.uint_field("writer_epoch") == Ok(self.epoch)
            && event.payload.str_field("format") == Ok("DECIMAL")
            && event.payload.str_field("session_id") == Ok(self.session.hex().as_str())
            && event.payload.str_field("opening_digest") == Ok(self.opening.hex().as_str())
            && event.payload.uint_field("start") == Ok(self.start)
            && event.payload.uint_field("end_exclusive") == Ok(self.end)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct WitnessFile<'a> {
    path: &'a Path,
    pin: Option<WitnessPin>,
}

#[derive(Clone, Copy)]
enum WitnessPin {
    LegacyCanonical(Digest),
    RawBytesV1(Digest),
}

impl<'a> WitnessFile<'a> {
    pub(crate) fn configured(block: &'a Json) -> Result<Option<Self>> {
        let field = |name| block.get(name).map(|v| v.as_str()
            .ok_or(EconError::Unsupported("invalid external account witness configuration"))).transpose();
        let path = field("account_witness")?;
        let format = field("account_witness_digest_format")?;
        let pin = field("account_witness_sha256")?.map(|value| {
            if !value.is_ascii() {
                return Err(EconError::Unsupported("invalid account witness SHA-256"));
            }
            Digest::parse_hex(value)
        }).transpose()?;
        let pin = match (format, pin) {
            (None, pin) => pin.map(WitnessPin::LegacyCanonical),
            (Some("RAW_BYTES_V1"), Some(digest)) => Some(WitnessPin::RawBytesV1(digest)),
            _ => return Err(EconError::Unsupported("account witness digest format requires a supported pin")),
        };
        match path {
            None if pin.is_none() => Ok(None),
            Some(name) if !name.is_empty() && name == name.trim() && !name.contains('\0') =>
                Ok(Some(Self { path: Path::new(name), pin })),
            _ => Err(EconError::Unsupported("invalid or missing account witness path")),
        }
    }

    pub(crate) fn reserved_only(self) -> bool {
        self.pin.is_none() && matches!(self.path.try_exists(), Ok(false))
    }

    fn read(self) -> Result<Json> {
        // Hash and parse the same read. A mismatch never selects another format.
        let text = std::fs::read_to_string(self.path)
            .map_err(|e| EconError::InvalidInput(format!("cannot read account witness: {e}")))?;
        let mismatch = || EconError::Conflict { what: "configured external account witness digest differs" };
        if let Some(WitnessPin::RawBytesV1(pin)) = self.pin {
            if Digest::of(text.as_bytes()) != pin {
                return Err(mismatch());
            }
        }
        let value = Json::parse(&text)?;
        if let Some(WitnessPin::LegacyCanonical(pin)) = self.pin {
            if Digest::of_json(&value) != pin {
                return Err(mismatch());
            }
        }
        Ok(value)
    }
}

/// Private disk checkpoint for the trusted economic authority. Identity includes
/// the exact opening state and stream, plus reconciliation metadata that would
/// otherwise be lost when the historical event bodies are skipped.
struct EconomicCheckpoint {
    anchor: RecoveryAnchor,
    prior_horizon: i64,
    witnessed_account: bool,
    image: Json,
}

pub(crate) const ECONOMIC_CHECKPOINT_SCHEMA: &str = "myrmeon-economic-checkpoint/3";
fn read_economic_checkpoint(path: &Path, stream: &str, opening: Digest) -> Result<Option<EconomicCheckpoint>> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(EconError::InvalidInput(format!("economic checkpoint open: {e}"))),
    };
    let max = myrmeon_core::json::MAX_PERSISTED_ECONOMIC_STATE_BYTES;
    let mut raw = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut raw)
        .map_err(|e| EconError::InvalidInput(format!("economic checkpoint read: {e}")))?;
    if raw.len() > max { return Err(EconError::InvalidInput("economic checkpoint too large".into())); }
    let mut value = Json::parse_persisted_economic_state(std::str::from_utf8(&raw)
        .map_err(|_| EconError::InvalidJson("economic checkpoint UTF-8".into()))?)?;
    drop(raw);
    crate::economic_checkpoint::reject_legacy(&value)?;
    if value.str_field("schema")? != ECONOMIC_CHECKPOINT_SCHEMA || value.str_field("stream_id")? != stream
        || Digest::parse_hex(value.str_field("opening_digest")?)? != opening {
        return Err(EconError::Conflict { what: "economic checkpoint scope/opening state mismatch" });
    }
    let seal = Digest::parse_hex(value.str_field("checkpoint_digest")?)?;
    if let Json::Object(ref mut fields) = value { fields.remove("checkpoint_digest"); }
    if Digest::of_json(&value) != seal { return Err(EconError::Conflict { what: "economic checkpoint seal mismatch" }); }
    let anchor = RecoveryAnchor { epoch: value.uint_field("epoch")?, sequence: value.uint_field("sequence")?,
        event_id: Digest::parse_hex(value.str_field("event_id")?)? };
    let prior_horizon = value.int_field("prior_horizon")?;
    let witnessed_account = value.bool_field("witnessed_account")?;
    let Json::Object(mut fields) = value else { return Err(EconError::InvalidJson("economic checkpoint object".into())); };
    let image = fields.remove("image").ok_or(EconError::NotFound { what: "economic checkpoint image" })?;
    Ok(Some(EconomicCheckpoint { anchor, prior_horizon, witnessed_account, image }))
}

fn save_economic_checkpoint(path: &Path, stream: &str, opening: Digest, checkpoint: EconomicCheckpoint) -> Result<()> {
    let a = checkpoint.anchor;
    let body = Json::object().set("schema", Json::str(ECONOMIC_CHECKPOINT_SCHEMA))
        .set("stream_id", Json::str(stream)).set("opening_digest", Json::str(opening.hex()))
        .set("epoch", Json::int(a.epoch as i64)).set("sequence", Json::int(a.sequence as i64))
        .set("event_id", Json::str(a.event_id.hex())).set("prior_horizon", Json::int(checkpoint.prior_horizon))
        .set("witnessed_account", Json::Bool(checkpoint.witnessed_account)).set("image", checkpoint.image);
    let seal = Digest::of_json(&body);
    let bytes = body.set("checkpoint_digest", Json::str(seal.hex())).canonical_bytes();
    if bytes.len() > myrmeon_core::json::MAX_PERSISTED_ECONOMIC_STATE_BYTES {
        return Err(EconError::InvalidInput("economic checkpoint exceeds local parser budget".into()));
    }
    // Validate the actual serialized form before replacing the old checkpoint.
    Json::parse_persisted_economic_state(std::str::from_utf8(&bytes).map_err(|_| EconError::InvalidJson("economic checkpoint UTF-8".into()))?)?;
    jsonutil::save_bytes_durable(path, &bytes)
}

/// A tape validator may reject coverage before any independent observations
/// are applied. It cannot replace a missing tape with an empty native report.
pub(crate) enum RecoveryProbe<'a, K> {
    Native(&'a mut dyn FnMut(&K) -> Result<NativeRecoveryReport>),
    #[cfg(feature = "polymarket-native")]
    ValidateTape(&'a mut dyn FnMut(&K) -> Result<()>),
}

// An event's issue time orders local replay. A correction booked after a
// restart can describe an earlier venue execution or account cut. Preserve
// the venue time for those facts so replaying the same verified statement
// does not make itself stale. Unrecognized evidence keeps the stricter clock.
fn account_event_floor(event: &DomainEvent) -> i64 {
    use myrmeon_core::event::DomainEventType::*;
    let p = &event.payload;
    let local = event.logical_time.ticks_ns;
    let report_time = || {
        let time = p.get("report")?.get("time")?;
        if time.str_field("timeline").ok()? != event.logical_time.timeline_id.as_str() {
            return None;
        }
        time.int_field("ticks_ns").ok().filter(|t| *t > 0)
    };
    match event.event_type {
        FillApplied | OrderTerminal => report_time(),
        OrderAcknowledged => match p.get("report").and_then(|r| r.str_field("provenance").ok()) {
            // Verified OPEN repairs a pre-existing order. Its issue time is
            // synthetic. The original installation and transport still count.
            Some("recovery-native-open" | myrmeon_core::oms::RECOVERED_PARTIAL_OPEN) => Some(0),
            _ => report_time(),
        },
        RecoveryObserved => match p.str_field("disposition").ok() {
            Some("ACCOUNT_DIFFERENCES") => p.get("witness").and_then(|w| w.int_field("cutoff_ns").ok()),
            Some("ACCOUNT_SETTLEMENT") => p.int_field("cutoff_ns").ok(),
            Some("FILL_TIME_EVIDENCE") => report_time(),
            // The account tape appends this receipt after the economic
            // FILL_APPLIED. Its observation time is local bookkeeping.
            None if event.fill_ref.is_some() && event.order_ref.is_some()
                && p.get("disposition").is_none()
                && p.str_field("source") == Ok("venue-account-trade-tape")
                && p.int_field("observed_logical_ns") == Ok(local) =>
                    p.int_field("occurrence_ns").ok().filter(|ns| *ns > 0),
            _ => None,
        },
        _ => None,
    }.filter(|ns| *ns >= 0).unwrap_or(local)
}

fn witnessed_account_event(event: &DomainEvent) -> bool {
    matches!(event.payload.get("disposition").and_then(Json::as_str),
        Some("ACCOUNT_SETTLEMENT" | "ACCOUNT_DIFFERENCES"))
}

fn restore_prefix<K: RecoveryKernel>(
    config: &RecoveryConfig,
    kernel: &mut K,
    target_epoch: Option<u64>,
    clock: &AuthorityClockHandle,
    account_source: RecoveryAccount<'_>,
    journal_head: Option<(u64, Digest)>,
    checkpoint_path: Option<&Path>,
    probe: Option<RecoveryProbe<'_, K>>,
) -> Result<RecoveryOutcome> {
    // A checkpoint is allowed only with an independent, current Journal head.
    if checkpoint_path.is_some() && (journal_head.is_none() || kernel.current_sequence() != 0) {
        return Err(EconError::Conflict { what: "economic checkpoint needs opening kernel and verified Journal head" });
    }
    let opening = checkpoint_path.map(|_| Digest::of_json(&kernel.semantic_state_json()));
    let checkpoint = match (checkpoint_path, opening) {
        (Some(path), Some(digest)) => read_economic_checkpoint(path, &config.stream_id, digest)?,
        _ => None,
    };
    let checkpoint_anchor = checkpoint.as_ref().map(|c| c.anchor);
    let checkpoint_horizon = checkpoint.as_ref().map_or(0, |c| c.prior_horizon);
    let checkpoint_account = checkpoint.as_ref().is_some_and(|c| c.witnessed_account);
    // 1. PostgreSQL read-only; fails before the kernel is mutated.
    let mut pg_connection = PgConnection::connect(&config.pg).map_err(|error| {
        EconError::InvalidInput(format!("recovery pg connect failed: {error}"))
    })?;
    let epochs = load_durable_epochs_after(
        &mut pg_connection, &config.stream_id, config.replay_through_epoch,
        config.max_events, checkpoint_anchor,
    )?;
    if let Some(expected) = journal_head {
        let observed = epochs.last().map(|epoch| (epoch.durable_prefix, epoch.durable_digest))
            .unwrap_or((0, Digest::ZERO));
        if observed != expected {
            return Ok(RecoveryOutcome::blocked("JOURNAL_RECOVERY_HEAD_MISMATCH",
                ReplayOutcome::default(), ReconciliationOutcome::not_attempted()));
        }
    }
    if epochs.is_empty() {
        return Ok(RecoveryOutcome::blocked(
            "NO_DURABLE_PREFIX",
            ReplayOutcome::default(),
            ReconciliationOutcome::not_attempted(),
        ));
    }
    let previously_witnessed_account = checkpoint_account || epochs.iter().flat_map(|epoch| &epoch.events).any(witnessed_account_event);
    let observations = load_reconciliation_inputs(config, account_source, previously_witnessed_account);
    let timeline = TimelineId::new(config.timeline.clone())?;
    let prior_epoch = epochs.last().expect("nonempty durable history").epoch;
    let next_epoch = target_epoch.unwrap_or(prior_epoch.checked_add(1)
        .ok_or(EconError::Overflow("recovery epoch"))?);
    if next_epoch <= prior_epoch {
        return Err(EconError::Conflict { what: "recovery writer epoch does not supersede durable history" });
    }
    // 3. Deterministic replay. No checkpoint is installed until its exact event and
    // the active Journal head have both been verified.
    if let Some(checkpoint) = checkpoint {
        kernel.install_economic_image(checkpoint.image, &checkpoint.anchor)?;
    }
    let paper_settlement = if matches!(account_source, RecoveryAccount::External(Some(_)))
        && probe.is_none() && checkpoint_path.is_none() && config.venue_tape.is_some()
    {
        paper_settlement::for_resume(kernel, &epochs, observations.account.as_ref())
    } else { None };
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    let mut wallet_guard = None;
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    let observations = {
        use paper_settlement::partial;
        let mut inputs = observations;
        let invalid = || EconError::Conflict { what: "controlled PAPER fee confirmation history mismatch" };
        if partial::first_marker() != paper_first_adapter::enabled()
            || partial::first_fee() != paper_first_adapter::enabled()
        {
            return Err(invalid());
        }
        if paper_first_adapter::enabled() {
            if probe.is_some() || checkpoint_path.is_some()
                || !matches!(account_source, RecoveryAccount::External(Some(_)))
                || !matches!(next_epoch, 2..=5) || next_epoch != prior_epoch + 1
            {
                return Err(invalid());
            }
            let opening = kernel.fee_confirmation_core().ok_or_else(invalid)?;
            if next_epoch == 2 && !partial::verify_first_prefix(opening, &epochs) {
                return Err(invalid());
            }
            // Later stopped starts still need the complete original /6 prefix.
            let wallet = Path::new("fixture-wallet-only.json");
            if wallet.try_exists().unwrap_or(true) {
                if paper_settlement.is_some() { return Err(invalid()); }
                let pin = jsonutil::load(wallet)?;
                wallet_guard = Some(partial::fee::Guard::wallet_only(
                    opening, &epochs, next_epoch, inputs.account.as_ref().ok_or_else(invalid)?, &pin,
                ).ok_or_else(invalid)?);
            } else if next_epoch > 3 && partial::witness(opening, epochs.get(..2).ok_or_else(invalid)?)
                .is_none_or(|p| p.str_field("schema") != Ok(partial::FIRST_SCHEMA))
            {
                return Err(invalid());
            }
            paper_first_adapter::project(&mut inputs)?;
        }
        inputs
    };
    let replay = replay_durable_epochs(&epochs, kernel)?;
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    let observations = if paper_first_adapter::enabled() {
        let core = kernel.fee_confirmation_core().ok_or(EconError::Unsupported("missing PAPER replay"))?;
        let mut inputs = observations;
        inputs.unsent = paper_first_adapter::verify_unsent(core, &epochs)?;
        inputs
    } else { observations };
    let base = if checkpoint_anchor.is_some() { checkpoint_horizon } else { 0 };
    let (prior_horizon, account_horizon) = epochs.iter().flat_map(|epoch| &epoch.events)
        .filter(|event| event.logical_time.timeline_id == timeline)
        .fold((base, base), |(clock, floor), event| {
            (clock.max(event.logical_time.ticks_ns), floor.max(account_event_floor(event)))
        });
    // Publish only the verified old durable state, before reconciliation emits new
    // facts. A failed save is a recorded diagnostic, never permission to discard
    // the previous image or claim a newer durable boundary.
    let mut checkpoint_status = "DISABLED".to_string();
    if let (Some(path), Some(opening), Some(epoch)) = (checkpoint_path, opening, kernel.current_stream_epoch()) {
        if replay.last_sequence > 0 {
            let anchor = RecoveryAnchor { epoch, sequence: replay.last_sequence, event_id: replay.last_event_id };
            checkpoint_status = match kernel.capture_economic_image().and_then(|image| save_economic_checkpoint(path, &config.stream_id, opening,
                EconomicCheckpoint { anchor, prior_horizon, witnessed_account: previously_witnessed_account, image })) {
                Ok(()) => "VERIFIED_PREFIX_SAVED".into(),
                Err(e) => format!("SAVE_FAILED: {e}"),
            };
        }
    }
    // A quiet PAPER restart can still append a reconciliation receipt. Retain
    // the two verified epoch ends for the two-replacement pause experiment.
    // Do not infer this evidence from a checkpoint or a native account report.
    let paper_ends = (matches!(account_source, RecoveryAccount::External(Some(_)))
        && probe.is_none() && checkpoint_path.is_none())
        .then(|| Json::array(epochs.iter().rev().take(2).map(|epoch| Json::object()
            .set("epoch", Json::int(epoch.epoch as i64))
            .set("sequence", Json::int(epoch.durable_prefix as i64))
            .set("event_id", Json::str(epoch.durable_digest.hex()))).collect()));
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    let fee_guard = {
        use paper_settlement::partial;
        let enrolled = partial::enabled() && partial::fee_marker();
        let proof = paper_settlement.as_ref().and_then(|p| p.str_field("schema").ok());
        #[cfg(not(feature = "paper-fee-fixtures"))]
        let wallet_guard: Option<partial::fee::Guard> = None;
        #[cfg(feature = "paper-fee-fixtures")]
        if paper_first_adapter::enabled() && (!enrolled || !partial::first_fee() || paper_ends.is_none()) {
            return Err(EconError::Conflict { what: "controlled PAPER fee confirmation history mismatch" });
        }
        if wallet_guard.is_some() {
            wallet_guard
        } else if (enrolled && paper_ends.is_some() && matches!(next_epoch, 2 | 3))
            || matches!(proof, Some(partial::FEE_SCHEMA | partial::SIBLING_SCHEMA | partial::FIRST_SCHEMA))
        {
            let invalid = || EconError::Conflict { what: "controlled PAPER fee confirmation history mismatch" };
            if !enrolled { return Err(invalid()); }
            Some(partial::fee::Guard::prepare(kernel.fee_confirmation_core().ok_or_else(invalid)?,
                &epochs, next_epoch, observations.account.as_ref().ok_or_else(invalid)?,
                paper_settlement.as_ref()).ok_or_else(invalid)?)
        } else { None }
    };
    let mut observations = observations;
    if paper_ends.is_some() && config.venue_tape.is_some() {
        observations.verify_paper_unsent(kernel, &epochs);
    }
    let mut outcome = probe_and_reconcile(config, kernel, clock, next_epoch, observations, RestoredPrefix {
        replay, prior_horizon, account_horizon, checkpoint_status,
        checkpoint_base: checkpoint_anchor.map_or(0, |anchor| anchor.sequence),
        checkpoint_details: Json::Null,
        native_report: None,
        previously_witnessed_account,
    }, probe)?;
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if paper_settlement::partial::first_marker() && !paper_settlement::partial::first_fee() {
        return Err(EconError::Conflict { what: "controlled PAPER fee profile changed" });
    }
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    if paper_first_adapter::enabled() && (!outcome.restore_complete || !paper_settlement::partial::first_fee()
        || (next_epoch <= 3 && fee_guard.is_none()))
    {
        return Err(EconError::Conflict { what: "controlled PAPER fee outbox incomplete" });
    }
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if let Some(guard) = fee_guard {
        if !kernel.fee_confirmation_core().is_some_and(|core| guard.matches(core)) {
            return Err(EconError::Conflict { what: "controlled PAPER fee confirmation outbox mismatch" });
        }
    }
    if let Some(ends) = paper_ends {
        outcome.diagnostics = outcome.diagnostics.set("verified_epoch_ends", ends);
        if let Some(witness) = paper_settlement {
            // Keep the actual replayed envelope digest independent of the
            // fixture's live buffer and the test parent's earlier SQL read.
            #[cfg(test)]
            if let [original, _] = epochs.as_slice() {
                if let Ok(start) = witness.uint_field::<usize>("durable_prefix") {
                    let count = 4;
                    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                    let count = if matches!(witness.str_field("schema"),
                        Ok(paper_settlement::partial::SCHEMA | paper_settlement::partial::FEE_SCHEMA
                            | paper_settlement::partial::SIBLING_SCHEMA | paper_settlement::partial::FIRST_SCHEMA))
                    {
                        use paper_settlement::partial;
                        let sibling = matches!(witness.str_field("schema"), Ok(partial::SIBLING_SCHEMA | partial::FIRST_SCHEMA));
                        if sibling {
                            let rejected = partial::SIBLING_MUTATIONS.into_iter().map(Json::str).collect();
                            outcome.diagnostics = outcome.diagnostics.set("fixture_sibling_rejections", Json::array(rejected));
                        }
                        if sibling || witness.str_field("schema") == Ok(partial::FEE_SCHEMA) {
                            let rejected = paper_settlement::partial::fee::MUTATIONS.into_iter().map(Json::str).collect();
                            outcome.diagnostics = outcome.diagnostics.set("fixture_fee_rejections", Json::array(rejected));
                        }
                        let rejected = paper_settlement::partial::MUTATIONS.into_iter().map(Json::str).collect();
                        outcome.diagnostics = outcome.diagnostics.set("fixture_partial_rejections", Json::array(rejected));
                        if sibling { 7 } else { 5 }
                    } else { count };
                    if let Some(rows) = original.events.get(start..).filter(|rows| rows.len() == count) {
                        let tail = Json::array(rows.iter().map(DomainEvent::to_json).collect());
                        outcome.diagnostics = outcome.diagnostics.set("fixture_epoch_one_tail",
                            Json::str(Digest::of_json(&tail).hex()));
                        // The last projected pre-pause event is independent of
                        // the callback checkpoint and the buffered tail.
                        #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                        if let Some(owner) = rows.first().and_then(|row| row.strategy_instance.as_ref()) {
                            let owned = original.events[..start].iter()
                                .filter(|row| row.strategy_instance.as_ref() == Some(owner));
                            if !owned.clone().any(|row| row.event_type == myrmeon_core::event::DomainEventType::FillApplied) {
                                if let Some(last) = owned.rev().find_map(crate::python_worker::observation) {
                                    outcome.diagnostics = outcome.diagnostics.set("fixture_callback_prior", last);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(history) = crate::worker::reviewed_events::history(&epochs, &witness) {
                let mut ids = Json::object();
                let origin = witness.uint_field::<u64>("service_epoch").unwrap_or(1);
                if let Some(source) = epochs.iter().find(|epoch| epoch.epoch == origin) {
                    for e in source.events.iter().rev().take(512) {
                        ids = ids.set(e.sequence.to_string(), Json::str(e.event_id.hex()));
                    }
                }
                outcome.diagnostics = outcome.diagnostics.set("paper_window_events", ids);
                outcome.diagnostics = outcome.diagnostics.set("paper_callback_history", history);
            }
            outcome.diagnostics = outcome.diagnostics.set("paper_settlement_witness", witness);
        }
    }
    Ok(outcome)
}

fn probe_and_reconcile<K: RecoveryKernel>(
    config: &RecoveryConfig, kernel: &mut K, clock: &AuthorityClockHandle, next_epoch: u64,
    mut observations: ReconciliationInputs, mut prefix: RestoredPrefix, probe: Option<RecoveryProbe<'_, K>>,
) -> Result<RecoveryOutcome> {
    match probe {
        #[cfg(feature = "polymarket-native")]
        Some(RecoveryProbe::ValidateTape(validate)) => validate(&*kernel)?,
        None => {}
        Some(RecoveryProbe::Native(collect)) => match collect(&*kernel) {
            Ok(report) => {
                apply_native_recovery_report(&mut observations, &report);
                prefix.native_report = Some(report);
            }
            Err(error) => {
                let issue = format!("NATIVE_RECOVERY_EVIDENCE: {error}");
                observations.differences.push(issue.clone());
                observations.liability_differences.push(issue);
            }
        }
    }
    reconcile_restored(config, kernel, clock, next_epoch, observations, prefix)
}

/// Read-only facts returned by a native venue adapter after durable replay.
///
/// `trades` and `terminals` are authoritative venue observations, never Journal
/// copies. `account` must be a complete verified account witness; an adapter that
/// cannot prove its coverage must return `None` so recovery remains blocked.
#[derive(Clone, Default)]
pub(crate) struct NativeRecoveryEvidence {
    pub trades: Vec<VenueTrade>,
    pub terminals: Vec<VenueTerminalWitness>,
    pub close_activations: Vec<myrmeon_core::event::VenueReport>,
    pub account: Option<Json>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryOrderState {
    Open,
    Terminal,
    Unknown,
    Conflict,
}

impl RecoveryOrderState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Terminal => "TERMINAL",
            Self::Unknown => "UNKNOWN",
            Self::Conflict => "CONFLICT",
        }
    }
}

/// One independently observed original client order. `issue` is an internal,
/// non-secret diagnostic; any issue (and every UNKNOWN/CONFLICT state) blocks
/// the liability verdict. Only OPEN and TERMINAL are covered outcomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryOrderObservation {
    pub client_order_id: String,
    pub state: RecoveryOrderState,
    pub venue_order_id: Option<String>,
    pub native_trade_ids: Vec<String>,
    pub issue: Option<String>,
}

impl RecoveryOrderObservation {
    pub(crate) fn is_resolved(&self) -> bool {
        matches!(self.state, RecoveryOrderState::Open | RecoveryOrderState::Terminal)
            && self.issue.is_none()
    }

    pub(crate) fn to_json(&self) -> Json {
        Json::object()
            .set("client_order_id", Json::str(self.client_order_id.clone()))
            .set("status", Json::str(self.state.as_str()))
            .set(
                "venue_order_id",
                self.venue_order_id.as_deref().map_or(Json::Null, Json::str),
            )
            .set(
                "native_trade_ids",
                Json::array(self.native_trade_ids.iter().map(Json::str).collect()),
            )
            .set("issue", self.issue.as_deref().map_or(Json::Null, Json::str))
    }
}

/// Account-wide working orders are a point-in-time observation, separate
/// from ledger-owned obligations and from historical trade coverage.
#[derive(Clone)]
pub(crate) enum WalletOpenInventory {
    Unverified,
    Observed { open_count: usize, external: Vec<Json> },
}

impl WalletOpenInventory {
    pub(crate) fn diagnostics(&self, doc: Json, recorded: usize) -> Json {
        let (count, inventory) = match self {
            Self::Unverified => (Json::Null, Json::object().set("status", Json::str("UNVERIFIED"))),
            Self::Observed { open_count, external } => {
                let n = external.len();
                let details = Json::object()
                    .set("status", Json::str("OBSERVED"))
                    .set("open_count", Json::int(*open_count as i64))
                    .set("external_count", Json::int(n as i64))
                    .set("details_truncated", Json::Bool(n > 32))
                    .set("external_orders", Json::array(external.iter().take(32).cloned().collect()));
                // A duplicate between durable and observed identities cannot
                // be excluded without a typed join. Never sum unknown overlap.
                let total = if recorded == 0 || n == 0 { Json::int(recorded.max(n) as i64) } else { Json::Null };
                (total, details)
            }
        };
        doc.set("recorded_external_order_count", Json::int(recorded as i64))
            .set("external_order_count", count).set("wallet_open_inventory", inventory)
    }
}

/// Typed result of a native recovery collection. `order_coverage_complete` is
/// true only for collectors that enumerated every local obligation needing
/// observation. A compatibility wrapper built from raw evidence therefore
/// cannot accidentally satisfy the narrower liability verdict.
#[cfg_attr(test, derive(Clone))]
#[derive(Default)]
pub(crate) struct NativeRecoveryReport {
    // Digest of the native inventory bracketing the signed point lookups.
    // The adopting writer must independently reproduce the same cut.
    pub local_client_inventory: Option<Digest>,
    // Display only after matching authenticated cuts. Never an order or liability witness.
    pub unmatched_client_candidates: Option<Json>,
    pub wallet_open_inventory: Option<WalletOpenInventory>,
    pub wallet_fill_history: Option<Json>,
    #[cfg(feature = "controlled-usdm-history")]
    pub usdm_history: Option<Json>,
    pub evidence: NativeRecoveryEvidence,
    pub orders: Vec<RecoveryOrderObservation>,
    pub issues: Vec<String>,
    pub order_coverage_complete: bool,
    #[cfg(feature = "client-range-fixtures")]
    pub unranged_spot: Option<myrmeon_core::core::SpotInventoryScan>,
    // Only a strict, fresh CLOB read can qualify an explicitly refused
    // attempt. A generic OPEN status alone may include DELAYED orders.
    pub refused_cancel_opens: BTreeMap<String, myrmeon_core::ids::SendAttemptId>,
}

/// The signed adapters verify the remote account, market, terms and cumulative
/// size. Only this module can assemble the corresponding replayed obligation set.
/// A kernel that does not support this proof must leave OPEN rows unresolved.
#[doc(hidden)]
pub struct RecoveryOpenOrders<'a> {
    report: &'a NativeRecoveryReport,
    expected: &'a BTreeSet<String>,
    refused: BTreeMap<String, &'static str>,
}

impl RecoveryOpenOrders<'_> {
    fn install(&mut self, core: &mut EconomicCore, logical: &LogicalTime, mono: &MonoTime) {
        use myrmeon_core::oms::OrderState;
        let orders = &self.report.orders;
        let evidence = &self.report.evidence;
        let mut native = BTreeMap::new();
        let mut executions = BTreeMap::new();
        let mut history = BTreeMap::<&str, Vec<&VenueTrade>>::new();
        let mut clients = BTreeSet::new();
        let open: BTreeSet<_> = orders.iter().filter(|o| o.state == RecoveryOrderState::Open)
            .map(|o| o.client_order_id.as_str()).collect();
        let mut staged = Vec::new();
        let mut refused_cancels = Vec::new();
        let effects: BTreeSet<&str> = evidence.trades.iter().map(|t| t.client_order_id.as_str())
            .chain(evidence.terminals.iter().map(|t| t.report.client_order_id.as_str()))
            .chain(evidence.close_activations.iter().map(|a| a.client_order_id.as_str()))
            .collect();
        // Collect every claimant before installing anything. A duplicate
        // discovered in the last row must invalidate the first one too.
        for row in orders {
            let client = row.client_order_id.as_str();
            if !clients.insert(client) {
                self.refused.insert(client.into(), "duplicate native order observation");
            }
            let Some(order) = core.order_by_client_id(client) else {
                self.refused.insert(client.into(), "native observation has no local order");
                continue;
            };
            // An unresolved lookup with no proposed effect already has its own
            // blocking issue. An OPEN sibling must not create a second dispute
            // for that missing observation. Still check all competing claims.
            if !self.expected.contains(client)
                || (!row.is_resolved() && (row.state != RecoveryOrderState::Unknown || effects.contains(client)))
            {
                self.refused.insert(client.into(), "order outside verified recovery obligations");
            }
            if let Some(id) = row.venue_order_id.as_deref() {
                register_claim(&mut native, &order.instrument, id, client, &mut self.refused);
            }
            for id in &row.native_trade_ids {
                register_claim(&mut executions, &order.instrument, id, client, &mut self.refused);
            }
        }
        for trade in &evidence.trades {
            let client = trade.client_order_id.as_str();
            history.entry(client).or_default().push(trade);
            if !clients.contains(client) {
                self.refused.insert(client.into(), "native trade outside observed orders");
            }
            if let Some(instrument) = &trade.instrument {
                register_claim(&mut native, instrument, &trade.venue_order_id, client, &mut self.refused);
                register_claim(&mut executions, instrument, &trade.native_trade_id, client, &mut self.refused);
            }
        }
        for report in evidence.terminals.iter().map(|t| &t.report).chain(&evidence.close_activations) {
            let client = report.client_order_id.as_str();
            if !clients.contains(client) || open.contains(client) {
                self.refused.insert(client.into(), "conflicting terminal or close activation");
            }
            register_claim(&mut native, &report.instrument, &report.venue_order_id, client, &mut self.refused);
        }
        // A fill waiting for payment or an earlier execution is neither a
        // booked lot nor necessarily an acknowledged order. Protect both
        // identities before any sibling can install a new native binding.
        for pending in core.pending_execution_claims() {
            let client = pending.client_order_id.as_str();
            if !pending.venue_order_id.is_empty() {
                register_claim(&mut native, &pending.instrument, &pending.venue_order_id, client, &mut self.refused);
            }
            if let Some(id) = pending.native_trade_id.as_deref() {
                register_claim(&mut executions, &pending.instrument, id, client, &mut self.refused);
            }
        }
        // Resident settled orders may already own an id without appearing
        // in this recovery report. Native numbers are scoped to a symbol.
        for (_, order) in core.orders() {
            let client = order.client_order_id.as_str();
            if let Some(id) = &order.venue_order_id {
                if let Some(owner) = native.get(&(&order.instrument, id.as_str())).filter(|&&c| c != client) {
                    self.refused.insert((*owner).into(), "native order already bound to a different client");
                }
            }
            for fill in &order.fills {
                if let Some(owner) = executions.get(&(&order.instrument, fill.native_trade_id.as_str())).filter(|&&c| c != client) {
                    self.refused.insert((*owner).into(), "native fill already bound to a different client");
                }
            }
        }
        // A contradictory terminal must be durable before a new fill in this
        // batch can close the old gap. Do not charge or release anything here.
        terminal::preflight(self.report, &history, &mut self.refused, core, logical, mono);
        for row in orders.iter().filter(|row| row.state == RecoveryOrderState::Open) {
            let client = row.client_order_id.as_str();
            if self.refused.contains_key(client) { continue; }
            let trades = history.get(client).map(Vec::as_slice).unwrap_or_default();
            let Some(order) = core.order_by_client_id(client) else { continue; };
            if !self.report.order_coverage_complete || logical.timeline_id != *core.timeline()
                || !verified_open(core, order, row, trades, self.report.local_client_inventory.is_some())
            {
                self.refused.insert(client.into(), "native OPEN identity or execution history unverified");
                continue;
            }
            // The trade pass deduplicates previously booked executions. The
            // acceptance itself must therefore recover the correct state.
            let (expected, provenance) = if order.filled_qty.is_positive() {
                (OrderState::PartiallyFilled, myrmeon_core::oms::RECOVERED_PARTIAL_OPEN)
            } else {
                (OrderState::Acked, "recovery-native-open")
            };
            // This batch comes only from a fresh native collector. An
            // offline tape, an uncertain DELETE, or a new unbooked trade
            // cannot make another attempt eligible. Bind the attempt from
            // before any acceptance correction, including after restart.
            if order.cancel_transport == Some(myrmeon_core::event::TransportKind::CancelRefused)
                && order.cancel_attempt.is_some_and(|attempt|
                    self.report.refused_cancel_opens.get(client) == Some(&attempt))
                && order.product == myrmeon_core::ids::Product::PredictionClaim
                && verified_execution_total(core, order, row, trades) == Some(order.filled_qty)
            {
                if let (Some(attempt), Some(id), Ok(total)) = (
                    order.cancel_attempt, order.venue_order_id.as_deref(),
                    myrmeon_core::ledger::cash_to_qty(order.filled_qty),
                ) {
                    refused_cancels.push((client, order.id, attempt, id.to_owned(), total));
                }
            }
            if order.state == expected { continue; }
            staged.push((expected, order.filled_qty, myrmeon_core::event::VenueReport {
                claim_position: None,
                venue: order.venue.clone(),
                account: core.config().descriptor.account.clone(),
                instrument: order.instrument.clone(),
                client_order_id: client.into(),
                venue_order_id: row.venue_order_id.clone().expect("verified native order id"),
                native_trade_id: None, kind: VenueReportKind::Accepted,
                gross_quote: None, qty: Qty::ZERO, price: Price::ZERO,
                fee: Cash::ZERO, fee_asset: core.config().quote.clone(),
                time: logical.clone(), provenance: provenance.into(),
            }));
        }
        for (expected, booked, ack) in staged {
            if core.apply_report(&ack, logical, mono).is_err()
                || core.order_by_client_id(&ack.client_order_id).is_none_or(|o|
                    o.state != expected || o.filled_qty != booked
                    || o.venue_order_id.as_deref() != Some(&ack.venue_order_id))
            {
                self.refused.insert(ack.client_order_id, "native OPEN acceptance refused");
            }
        }
        for (client, order, attempt, id, total) in refused_cancels {
            if !self.refused.contains_key(client)
                && core.confirm_cancel_refusal_open(order, attempt, &id, total, logical, mono).is_err()
            {
                self.refused.insert(client.into(), "native cancellation refusal remains unresolved");
            }
        }
    }
}

fn register_claim<'a>(
    claims: &mut BTreeMap<(&'a myrmeon_core::ids::InstrumentId, &'a str), &'a str>,
    instrument: &'a myrmeon_core::ids::InstrumentId,
    id: &'a str,
    client: &'a str,
    refused: &mut BTreeMap<String, &'static str>,
) {
    if let Some(previous) = claims.insert((instrument, id), client).filter(|&last| last != client) {
        for owner in [client, previous] {
            refused.insert(owner.into(), "conflicting clients for native order or trade id");
        }
    }
}

fn verified_prediction_id(native: &str) -> bool {
    native.strip_prefix("0x").is_some_and(|id| id.len() == 64
        && Digest::parse_hex(id).is_ok_and(|d| d != Digest::ZERO && d.hex() == id))
}

fn verified_open(
    core: &EconomicCore,
    order: &myrmeon_core::oms::OrderEntry,
    row: &RecoveryOrderObservation,
    trades: &[&VenueTrade],
    indexed: bool,
) -> bool {
    use myrmeon_core::ids::{Mode, Product};
    use myrmeon_core::oms::OrderState;
    let descriptor = &core.config().descriptor;
    let Some(native) = row.venue_order_id.as_deref() else { return false; };
    let Some(terms) = order.native_order.as_ref() else { return false; };
    if !matches!(descriptor.mode, Mode::Live | Mode::LiveControlled)
        || descriptor.venue != order.venue || descriptor.product != order.product
        || core.instrument_base(&order.instrument).is_none()
        || order.client_order_id.as_str() != row.client_order_id
        || !order.is_open() || order.terminal_cumulative_qty.is_some()
        || order.close_authority_ref.is_some() || order.close_activation_qty.is_some()
        || order.venue_order_id.as_deref().is_some_and(|old| old != native)
        || order.state == OrderState::PartiallyFilled && !order.filled_qty.is_positive()
        || (order.filled_qty.is_positive() || order.state == OrderState::Acked) && order.venue_order_id.is_none()
    { return false; }
    // Indexed list and USD-M OPEN reports can retain a known liability
    // only. They can neither repair a missing identity nor book an execution.
    if indexed && order.venue.as_str() == "binance" && (order.product == Product::Perpetual
        || order.product == Product::Spot && matches!(terms.order_type.as_str(), "OCO" | "OTO" | "OTOCO"))
    {
        let known = order.venue_order_id.as_deref() == Some(native)
            && matches!((order.state, order.filled_qty.is_zero()),
                (OrderState::Acked, true) | (OrderState::PartiallyFilled, false));
        let mut parts = native.split(':');
        let tag = parts.next();
        let id = parts.next();
        if parts.next().is_some() { return false; }
        let valid = match order.product {
            Product::Spot => tag.is_some_and(|s| s == terms.order_type.to_ascii_lowercase())
                && id.is_some_and(|s| s.parse::<u64>().is_ok_and(|n| s == n.to_string())),
            Product::Perpetual => (id.is_none() || tag == Some("algo"))
                && id.or(tag).is_some_and(|s| s.parse::<u64>().is_ok_and(|n| n > 0 && s == n.to_string())),
            _ => false,
        };
        return known && valid && order.filled_qty < order.qty
            && verified_execution_total(core, order, row, trades) == Some(order.filled_qty);
    }
    let supported = match (order.venue.as_str(), order.product) {
        ("binance" | "binance-spot", Product::Spot) => {
            native.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == native)
                && terms.quote_order_qty.is_none()
                && !matches!(terms.order_type.as_str(), "OCO" | "OTO" | "OTOCO")
        }
        ("polymarket", Product::PredictionClaim) => {
            matches!(terms.order_type.as_str(), "GTC" | "GTD")
                && verified_prediction_id(native)
        }
        _ => false,
    };
    if !supported { return false; }
    verified_execution_total(core, order, row, trades).is_some_and(|total| total < order.qty)
}

/// The same typed history must support both an OPEN and a terminal verdict.
/// Each execution occurs exactly once and accounts for the original booked
/// quantity, fee, consideration and occurrence time before any correction.
fn verified_execution_total(
    core: &EconomicCore,
    order: &myrmeon_core::oms::OrderEntry,
    row: &RecoveryOrderObservation,
    trades: &[&VenueTrade],
) -> Option<Cash> {
    let native = row.venue_order_id.as_deref()?;
    // OPEN requires explicit resting terms. A legacy terminal may instead
    // have the adapter's implicit LIMIT/IOC or FAK contract.
    let descriptor = &core.config().descriptor;
    let mut ids = BTreeSet::new();
    let mut cumulative = Cash::ZERO;
    let booked: BTreeMap<_, _> = order.fills.iter().map(|f| (f.native_trade_id.as_str(), f)).collect();
    let mut verified_booked = 0;
    let mut booked_qty = Cash::ZERO;
    let native_quote = descriptor.mode.requires_native_consideration(order.product)
        || order.native_order.as_ref().is_some_and(|t| t.sor == Some(true)) || order.buy_budget.is_some();
    for trade in trades {
        if !ids.insert(trade.native_trade_id.as_str()) || trade.native_trade_id.trim().is_empty()
            || trade.instrument.as_ref() != Some(&order.instrument)
            || trade.client_order_id != row.client_order_id || trade.venue_order_id != native
            || trade.side != order.side || !trade.qty.is_positive() || !trade.price.is_positive()
            || trade.fee_asset.is_none() || trade.gross_quote.is_some() != native_quote
            || trade.gross_quote.is_some_and(|v| !v.is_positive())
            || trade.claim_position.is_some_and(|position| {
                descriptor.venue.as_str() != "polymarket" || position.validate(&trade.native_trade_id).is_err()
            })
        { return None; }
        let Ok(next) = cumulative.checked_add(Cash::from(trade.qty)) else { return None; };
        cumulative = next;
        if let Some(fill) = booked.get(trade.native_trade_id.as_str()) {
            if fill.venue_order_id != native || fill.qty != Cash::from(trade.qty)
                || fill.price != trade.price || fill.fee != trade.fee
                || trade.fee_asset.as_ref() != Some(&fill.fee_asset)
                || fill.gross_quote.is_some_and(|q| trade.gross_quote != Some(q))
                || fill.claim_position.is_some() && fill.claim_position != trade.claim_position
                || fill.trade_occurrence_ns.is_some_and(|t| trade.at_ns != t)
            { return None; }
            let Ok(next) = booked_qty.checked_add(fill.qty) else { return None; };
            booked_qty = next;
            verified_booked += 1;
        }
    }
    (verified_booked == order.fills.len() && booked_qty == order.filled_qty
        && row.native_trade_ids.len() == ids.len()
        && row.native_trade_ids.iter().all(|id| ids.remove(id.as_str()))).then_some(cumulative)
}

#[cfg(test)]
impl NativeRecoveryReport {
    pub(crate) fn from_evidence(evidence: NativeRecoveryEvidence) -> Self {
        Self {
            evidence,
            orders: Vec::new(),
            issues: Vec::new(),
            order_coverage_complete: false,
            ..Default::default()
        }
    }
}

fn apply_native_recovery_report(inputs: &mut ReconciliationInputs, report: &NativeRecoveryReport) {
    inputs.observed_trades = Some(report.evidence.trades.clone());
    inputs.terminals = report.evidence.terminals.clone();
    inputs.observed_open_client_order_ids = report
        .orders
        .iter()
        .filter(|order| order.state == RecoveryOrderState::Open && order.issue.is_none())
        .map(|order| order.client_order_id.clone())
        .collect();
    inputs.observed_open_client_order_ids.sort();
    inputs.observed_open_client_order_ids.dedup();
    inputs.differences.retain(|row| !row.starts_with("VENUE_TAPE:") && !row.starts_with("TERMINAL_WITNESS:"));
    inputs.liability_differences.retain(|row| !row.starts_with("VENUE_TAPE:") && !row.starts_with("TERMINAL_WITNESS:"));
    // A selected file is authoritative, even when a native adapter could
    // supply a different cut. A failed pin cannot be erased by collection.
    if let Some(account) = report.evidence.account.as_ref().filter(|_| !inputs.account_witness_configured) {
        inputs.account = Some(account.clone());
        inputs.account_witness_configured = true;
        inputs.account_source = "NATIVE_READ_ONLY";
        inputs.differences.retain(|row| !row.starts_with("ACCOUNT_WITNESS:")
            && !row.starts_with("EXTERNAL_ACCOUNT_WITNESS_REQUIRED:"));
    }
    // Collection issues block both the strict path and the narrower liability
    // verdict. They are kept separate from account-proof gaps, which only block
    // the strict path. Report issues are not removed by a later successful proof.
    for issue in &report.issues {
        let row = format!("LIABILITY_COLLECTION: {issue}");
        inputs.differences.push(row.clone());
        inputs.liability_differences.push(row);
    }
    for order in &report.orders {
        if order.is_resolved() {
            continue;
        }
        let row = format!(
            "LIABILITY_ORDER: {}: {}: {}",
            order.client_order_id,
            order.state.as_str(),
            order.issue.as_deref().unwrap_or(order.state.as_str())
        );
        inputs.differences.push(row.clone());
        inputs.liability_differences.push(row);
    }
}

#[cfg(test)]
fn apply_native_recovery_evidence(inputs: &mut ReconciliationInputs, evidence: NativeRecoveryEvidence) {
    apply_native_recovery_report(inputs, &NativeRecoveryReport::from_evidence(evidence));
}

struct ReconciliationInputs {
    paper_range: Option<PaperRange>,
    venue_exports_absent: bool,
    paper_unsent_coverage: bool,
    paper_mixed_coverage: bool,
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    unsent: Option<paper_first_adapter::Unsent>,
    simulator_header: Option<Json>,
    differences: Vec<String>,
    /// Issues that say something about Myrmeon's own orders, fills or terminal
    /// coverage. Account-proof gaps are intentionally not recorded here.
    liability_differences: Vec<String>,
    observed_trades: Option<Vec<VenueTrade>>,
    terminals: Vec<VenueTerminalWitness>,
    observed_open_client_order_ids: Vec<String>,
    account: Option<Json>,
    account_witness_configured: bool,
    account_source: &'static str,
}

impl ReconciliationInputs {
    // The trade reader also accepts legacy tapes without a companion. That
    // format cannot witness an empty venue history for a new execution.
    fn verify_paper_unsent<K: RecoveryKernel>(&mut self, kernel: &K, epochs: &[DurableEpoch]) {
        let witnessed = self.account_source == "EXTERNAL"
            && self.account_witness_configured && self.account.is_some()
            && self.simulator_header.is_some() && self.observed_open_client_order_ids.is_empty();
        self.paper_unsent_coverage = witnessed && self.terminals.is_empty()
            && self.observed_trades.as_ref().is_some_and(Vec::is_empty)
            && kernel.paper_unsent_coverage(epochs);
        self.paper_mixed_coverage = witnessed && !self.terminals.is_empty()
            && self.observed_trades.is_some()
            && kernel.paper_mixed_coverage(epochs, &self.terminals);
    }
}

fn load_reconciliation_inputs(
    config: &RecoveryConfig,
    account_source: RecoveryAccount<'_>,
    previously_witnessed_account: bool,
) -> ReconciliationInputs {
    let venue_exports_absent = config.venue_tape.as_deref().is_none_or(crate::venue::venue_history_absent);
    // 2. Load the independent tape before mutating the kernel, so an unavailable tape
    //    cannot leave a half-restored core behind.
    let mut differences = Vec::new();
    let mut liability_differences = Vec::new();
    // The terminal and trade evidence form one batch. A valid trade-only
    // legacy tape and a valid prefix interrupted before a terminal still
    // pass this check. A contradictory companion invalidates both inputs.
    let (observed_trades, terminals, simulator_header) = config.venue_tape.as_deref().and_then(|path| {
        let pair = crate::venue::read_venue_history(path)
            .map_err(|err| format!("TERMINAL_WITNESS: {err}"))
            .and_then(|(records, terminals, header)| {
                decode_venue_tape(records).map(|trades| (Some(trades), terminals, header))
                    .map_err(|err| format!("VENUE_TAPE: {err}"))
            });
        match pair {
            Ok(evidence) => Some(evidence),
            Err(row) => {
                differences.push(row.clone());
                liability_differences.push(row);
                None
            }
        }
    }).unwrap_or_default();
    let account_witness_path = match account_source {
        RecoveryAccount::External(source) => source.filter(|file| !file.reserved_only()),
        _ => None,
    };
    let external_account = matches!(account_source, RecoveryAccount::External(_)) || previously_witnessed_account;
    if external_account && account_witness_path.is_none() {
        differences.push("EXTERNAL_ACCOUNT_WITNESS_REQUIRED: balances, settlements and coverage are unobserved".into());
    }
    let account = account_witness_path.map(WitnessFile::read).transpose()
        .unwrap_or_else(|err| { differences.push(format!("ACCOUNT_WITNESS: {err}")); None });
    let source = if external_account { "EXTERNAL" } else {
        match account_source {
            RecoveryAccount::ClosedLocalSimulator | RecoveryAccount::LocalPaperRange(_) => "CLOSED_LOCAL_SIMULATOR",
            _ => "TRADE_TAPE_ONLY",
        }
    };
    ReconciliationInputs {
        paper_range: match account_source {
            RecoveryAccount::LocalPaperRange(range) if !external_account => Some(range),
            _ => None,
        },
        paper_unsent_coverage: false,
        paper_mixed_coverage: false,
        #[cfg(all(test, feature = "paper-fee-fixtures"))]
        unsent: None,
        venue_exports_absent,
        differences, liability_differences, observed_trades, terminals, simulator_header, account,
        observed_open_client_order_ids: Vec::new(), account_source: source,
        account_witness_configured: account_witness_path.is_some(),
    }
}

struct RestoredPrefix {
    replay: ReplayOutcome,
    prior_horizon: i64,
    account_horizon: i64,
    checkpoint_status: String,
    checkpoint_base: u64,
    checkpoint_details: Json,
    native_report: Option<NativeRecoveryReport>,
    previously_witnessed_account: bool,
}

fn reconcile_restored<K: RecoveryKernel>(
    config: &RecoveryConfig,
    kernel: &mut K,
    clock: &AuthorityClockHandle,
    next_epoch: u64,
    observations: ReconciliationInputs,
    prefix: RestoredPrefix,
) -> Result<RecoveryOutcome> {
    let ReconciliationInputs {
        paper_range,
        paper_unsent_coverage, paper_mixed_coverage,
        #[cfg(all(test, feature = "paper-fee-fixtures"))]
        unsent,
        venue_exports_absent,
        mut differences, mut liability_differences, mut observed_trades, mut terminals, simulator_header,
        observed_open_client_order_ids, account, account_source, account_witness_configured,
    } = observations;
    let RestoredPrefix {
        replay, prior_horizon, account_horizon, checkpoint_status, checkpoint_base, checkpoint_details,
        mut native_report, previously_witnessed_account,
    } = prefix;
    let timeline = TimelineId::new(config.timeline.clone())?;
    let prior_risk = kernel.prior_risk_cut()?;
    // These scope checks describe the replayed state BEFORE evidence can turn
    // obligations into terminal/resolved orders. A post-apply all-GTC check is
    // vacuous and lets a non-GTC order escape the narrow lane.
    let pending_installations_before = kernel.pending_recovery_installations();
    let pending_redemptions_before = kernel.pending_recovery_redemptions();
    // Acceptance reserves capital before installation creates a client row.
    // Neither an empty venue set nor a matching balance can complete that row.
    if pending_installations_before != 0 {
        let issue = format!("PENDING_ORDER_INSTALL: missing OMS installation evidence for {pending_installations_before} accepted order(s)");
        differences.push(issue.clone());
        liability_differences.push(issue);
    }
    // A valid companion prefix can end before a terminal while the trade
    // tape and account balances still reconcile. Capture that gap before any
    // recovery observation can supply an identity missing from durable replay.
    let mut paper_terminal_coverage = native_report.is_none() && config.venue_tape.is_some()
        && observed_trades.is_some() && pending_installations_before == 0
        && !pending_redemptions_before && kernel.paper_terminal_coverage(&terminals);
    // Capture the exact old close before begin_recovery_epoch advances the writer.
    let local_close = paper_range.is_some_and(|pin| {
        kernel.closed_paper_range().is_some_and(|event| pin.matches(event))
    });
    let pre_apply_gtc_only = kernel.recovery_obligations_gtc_only();
    let mut expected_liability_ids = kernel.recovery_obligation_client_order_ids();
    expected_liability_ids.sort();
    expected_liability_ids.dedup();
    let expected_liability_set: BTreeSet<String> = expected_liability_ids.iter().cloned().collect();
    let mut observed_open: BTreeSet<String> = observed_open_client_order_ids.into_iter().collect();
    // A trade-only export can close an order without ever looking up its
    // original identity. Do not install it and lose the obligation on retry.
    // Native batches still pass the per-order history and coverage checks
    // below. The simulator verifies terminal totals against its full tape.
    let missing_rescan = kernel.shutdown_rescan().is_some_and(|(mode, handed_off)| {
        use myrmeon_core::ids::Mode;
        let source = match mode {
            Mode::LiveControlled => native_report.as_ref().is_some_and(|r| r.order_coverage_complete),
            Mode::Live => native_report.as_ref().is_some_and(|r| {
                r.local_client_inventory.is_some() && r.order_coverage_complete
                    && r.issues.is_empty() && r.orders.iter().all(RecoveryOrderObservation::is_resolved)
                    && handed_off.iter().all(|id| r.orders.iter().any(|row| &row.client_order_id == id))
            }),
            Mode::Paper if native_report.is_none() && simulator_header.is_some() => {
                let covered: BTreeSet<_> = terminals.iter().map(|t| t.report.client_order_id.as_str()).collect();
                handed_off.iter().all(|id| covered.contains(id.as_str()))
            }
            _ => false,
        };
        !source || kernel.external_order_count() != 0
    });
    if missing_rescan {
        let issue = "SHUTDOWN_HANDOFF_RESCAN_REQUIRED".to_owned();
        differences.push(issue.clone());
        liability_differences.push(issue);
        observed_open.clear();
        observed_trades = None;
        terminals.clear();
        native_report = None;
    }
    let mono = clock.now();
    let observed_utc_ns = clock.utc_now_ns();
    let trade_horizon = observed_trades.iter().flatten().map(|trade| trade.at_ns).max().unwrap_or(0);
    let terminal_horizon = terminals.iter().filter(|r| r.report.time.timeline_id == timeline)
        .map(|r| r.report.time.ticks_ns).max().unwrap_or(0);
    let activations = native_report.as_ref().map(|report| report.evidence.close_activations.as_slice())
        .unwrap_or_default();
    let activation_horizon = activations.iter().filter(|r| r.time.timeline_id == timeline)
        .map(|r| r.time.ticks_ns).max().unwrap_or(0);
    let logical_ns = prior_horizon.max(observed_utc_ns).max(trade_horizon).max(terminal_horizon).max(activation_horizon);
    let logical = LogicalTime::new(timeline.clone(), logical_ns);
    kernel.begin_recovery_epoch(next_epoch);
    if let Some(core) = kernel.fee_confirmation_core().filter(|c| c.split_paper_terminals().next().is_some()) {
        if !differences.is_empty() || !observed_open.is_empty() || native_report.is_some()
            || simulator_header.is_none() || account_source != "EXTERNAL" || !account_witness_configured
            || pending_redemptions_before || account.as_ref().is_none_or(|w|
                !w.int_field("cutoff_ns").is_ok_and(|cut| cut <= observed_utc_ns && cut >= trade_horizon.max(terminal_horizon)))
        {
            return Err(managed_fee::invalid());
        }
        managed_fee::project(core, observed_trades.as_deref_mut().ok_or_else(managed_fee::invalid)?,
            &mut terminals, account.as_ref().ok_or_else(managed_fee::invalid)?, &logical, &mono)?;
        // Compare the verified gross-only view to the original replayed
        // owner, never to the shadow that already consumed a new debit.
        paper_terminal_coverage = core.paper_terminal_coverage(&terminals);
    }
    if native_report.is_none() {
        if let (Some(header), Some(trades)) = (simulator_header.as_ref(), observed_trades.as_deref()) {
            if let Err(error) = kernel.preflight_paper_tape(header, trades, &terminals, &logical, &mono) {
                let issue = format!("TERMINAL_WITNESS: {error}");
                differences.push(issue.clone());
                liability_differences.push(issue);
                paper_terminal_coverage = false;
                observed_trades = None;
                terminals.clear();
            }
        }
    }
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    if paper_first_adapter::enabled() {
        if !differences.is_empty() || native_report.is_some() || simulator_header.is_none() {
            return Err(EconError::Conflict { what: "controlled PAPER first fee tape incomplete" });
        }
        paper_first_adapter::validate_coverage(
            kernel.fee_confirmation_core(), observed_trades.as_deref(), &terminals, account.as_ref(), &logical, &mono, unsent,
        )?;
    }
    // Never infer acceptance from an offline tape or a client id alone.
    // Validate the whole typed batch against pre-apply obligations before
    // modifying any order. Keep independently verified siblings in FIFO order.
    if let Some(report) = native_report.as_mut().filter(|r|
        r.order_coverage_complete || !r.orders.is_empty())
    {
        let mut batch = RecoveryOpenOrders {
            report, expected: &expected_liability_set, refused: BTreeMap::new(),
        };
        kernel.reconcile_native_open(&mut batch, &logical, &mono);
        let refused = batch.refused;
        if !refused.is_empty() {
            observed_open.retain(|id| !refused.contains_key(id));
            if let Some(trades) = &mut observed_trades {
                trades.retain(|t| !refused.contains_key(&t.client_order_id));
            }
            terminals.retain(|t| !refused.contains_key(&t.report.client_order_id));
            report.evidence.close_activations.retain(|a| !refused.contains_key(&a.client_order_id));
            for row in &mut report.orders {
                if let Some(issue) = refused.get(&row.client_order_id) {
                    row.state = RecoveryOrderState::Conflict;
                    row.issue.get_or_insert_with(|| (*issue).into());
                }
            }
            #[cfg(feature = "controlled-usdm-history")]
            if report.usdm_history.is_some() {
                report.usdm_history = Some(Json::object().set("status", Json::str("UNVERIFIED")));
            }
            if report.wallet_fill_history.is_some() {
                report.wallet_fill_history = Some(Json::object().set("status", Json::str("UNVERIFIED")));
            }
            if report.wallet_open_inventory.is_some() {
                report.wallet_open_inventory = Some(WalletOpenInventory::Unverified);
            }
            for (client, issue) in refused {
                let detail = format!("LIABILITY_ORDER: {client}: {issue}");
                differences.push(detail.clone());
                liability_differences.push(detail);
            }
        }
    }
    let mut covered_ids: BTreeSet<String> = BTreeSet::new();
    let mut coverage_unique = true;
    if let Some(report) = &native_report {
        for order in &report.orders {
            if !covered_ids.insert(order.client_order_id.clone()) {
                coverage_unique = false;
            }
        }
    }
    let coverage_complete = native_report.as_ref().is_some_and(|report| {
        report.order_coverage_complete && coverage_unique && covered_ids == expected_liability_set
    });
    // Account-wide gaps do not erase verified local matches. This is a
    // diagnostic distinction only. Both admission verdicts still use all issues.
    let local_coverage = pending_installations_before == 0 && coverage_complete && native_report.as_ref().is_some_and(|report| {
        report.orders.iter().all(RecoveryOrderObservation::is_resolved)
            && report.issues.iter().all(|issue| matches!(issue.as_str(),
                "SPOT_OPEN_SET_MISMATCH" | "EXTERNAL_SPOT_OBLIGATION_UNRESOLVED"))
    });
    // Keep the original prefix unchanged until the entire native batch has
    // been checked. Never fold a fresh ACK, disputed sibling or execution
    // into a quarantine that claims to describe the pre-recovery ledger.
    #[cfg(feature = "client-range-fixtures")]
    if let Some((report, cut)) = native_report.as_ref().and_then(|r| r.unranged_spot.as_ref().map(|cut| (r, cut))) {
        if replay.last_sequence == 0 || kernel.current_sequence() != replay.last_sequence
            || !local_coverage || report.orders.iter().any(|row| row.state != RecoveryOrderState::Open)
            || kernel.quarantine_unranged_spot(cut, &logical, &mono).is_err()
        {
            let row = "UNRANGED_SPOT_OBSERVATION_REFUSED".to_string();
            differences.push(row.clone());
            liability_differences.push(row);
        }
    }
    let activations = native_report.as_ref().map(|report| report.evidence.close_activations.as_slice())
        .unwrap_or_default();
    // 4. Install witnessed whole-side child quantities before their fills.
    // Missing or conflicting authority blocks recovery without applying this tape.
    for report in activations {
        kernel.reconcile_close_activation(report, &logical, &mono)?;
    }
    let mut reconciliation = match &observed_trades {
        Some(trades) => reconcile_observed_raw(
            kernel,
            trades,
            &observed_open,
            &timeline,
            &mono.boot_namespace,
            logical_ns,
            mono.ticks_ns,
        ).unwrap_or_else(|err| {
            let row = format!("TRADE_RECONCILIATION: {err}");
            differences.push(row.clone());
            liability_differences.push(row);
            ReconciliationOutcome::not_attempted()
        }),
        None => ReconciliationOutcome::not_attempted(),
    };
    for record in &terminals {
        if let Err(err) = kernel.reconcile_terminal(record, &logical, &mono) {
            let row = format!("TERMINAL {}: {err}", record.report.client_order_id);
            differences.push(row.clone());
            liability_differences.push(row);
        }
    }
    if reconciliation.attempted || !terminals.is_empty() {
        // Only local open ids absent from the explicit OPEN observation are
        // unknown. A terminal witness must not replace observed-open ids with
        // every locally open id.
        add_unobserved_local_open(kernel, &observed_open, &mut reconciliation);
    }
    let mut history_verified = false;
    // A zero-fill OPEN has no trade or terminal timestamp. History predating
    // the original durable order still cannot certify the recovered account.
    let history_floor = kernel.account_history_floor(account_horizon)
        .max(trade_horizon).max(terminal_horizon).max(activation_horizon);
    if let Some(witness) = account.as_ref().filter(|_| !missing_rescan) {
        match witness.int_field("cutoff_ns") {
            Ok(cutoff) if cutoff >= history_floor && cutoff <= observed_utc_ns => {
                if kernel.fee_confirmation_core().is_some_and(|c| c.split_paper_terminals().next().is_some())
                    && (!differences.is_empty() || !reconciliation.attempted
                        || !reconciliation.unknown_open_orders.is_empty() || !reconciliation.unresolved_fills.is_empty()
                        || !reconciliation.unattributable_trades.is_empty())
                {
                    return Err(managed_fee::invalid());
                }
                match kernel.reconcile_account(witness, &logical, &mono) {
                    Ok(items) => {
                        history_verified = items.is_empty();
                        differences.extend(items);
                    }
                    Err(err) => differences.push(format!("ACCOUNT_WITNESS: {err}")),
                }
            }
            _ => differences.push("ACCOUNT_WITNESS: cutoff does not cover the observed venue history at recovery".into()),
        }
    }
    // A typed report that claims to have enumerated obligations must really
    // cover the pre-apply local obligation set. Raw-evidence compatibility
    // reports (order_coverage_complete=false) keep the old strict path.
    if native_report
        .as_ref()
        .is_some_and(|report| report.order_coverage_complete)
        && !coverage_complete
    {
        let row = "LIABILITY_COVERAGE: native order observations do not cover all local obligations".to_string();
        differences.push(row.clone());
        liability_differences.push(row);
    }
    // A sealed local simulator can prove its entire finite order set, including
    // handed-off orders now resolved by the companion. Never generalize this
    // to a trade tape, native venue, archived order, or unclean writer.
    let local_range_covered = local_close && !missing_rescan && native_report.is_none()
        && account_source == "CLOSED_LOCAL_SIMULATOR" && simulator_header.is_some()
        && observed_trades.is_some() && differences.is_empty() && pending_installations_before == 0
        && !pending_redemptions_before && kernel.external_order_count() == 0
        && observed_open.is_empty() && kernel.paper_range_terminals(&terminals);
    let native_range_covered = native_report.as_ref().is_some_and(|report| {
        // The inventory runs on both sides of native observation. Preserve
        // actual open orders and their holds, with no recovered send queue.
        // The account proof is assessed independently of the namespace.
        report.local_client_inventory.is_some() && coverage_complete
            && report.issues.is_empty() && report.orders.iter().all(RecoveryOrderObservation::is_resolved)
            && history_verified && account_witness_configured
            && ((account_source == "NATIVE_READ_ONLY" && report.evidence.account.is_some())
                || account_source == "EXTERNAL" && account.is_some())
            && pending_installations_before == 0 && !pending_redemptions_before
            && !missing_rescan && differences.is_empty() && kernel.external_order_count() == 0
            && observed_open == report.orders.iter().filter(|row| row.state == RecoveryOrderState::Open)
                .map(|row| row.client_order_id.clone()).collect::<BTreeSet<_>>()
    });
    let requires_reverse_inventory = kernel.requires_reverse_inventory()
        && !local_range_covered && !native_range_covered;
    if requires_reverse_inventory {
        let row = "CLIENT_RANGE_REVERSE_INVENTORY_REQUIRED".to_string();
        differences.push(row.clone());
        liability_differences.push(row);
    }
    reconciliation.complete = reconciliation.attempted && !kernel.has_unresolved_settlement()
        && reconciliation.unknown_open_orders.is_empty() && reconciliation.unresolved_fills.is_empty()
        && reconciliation.unattributable_trades.is_empty() && differences.is_empty();
    let (restore_complete, reason) = if requires_reverse_inventory {
        (false, "CLIENT_RANGE_REVERSE_INVENTORY_REQUIRED")
    } else if missing_rescan {
        (false, "SHUTDOWN_HANDOFF_RESCAN_REQUIRED")
    } else if !reconciliation.attempted {
        (false, "VENUE_TAPE_NOT_CONFIGURED")
    } else if !reconciliation.complete {
        (false, "VENUE_RECONCILIATION_INCOMPLETE")
    } else {
        (true, "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE")
    };
    let observations_resolved = native_report.as_ref().is_some_and(|report| {
        report.issues.is_empty() && report.orders.iter().all(RecoveryOrderObservation::is_resolved)
    });
    // Distinct from restore_complete: this only asserts that Myrmeon's own
    // original orders/fills/terminals were covered by native evidence, or that
    // the strict proof already completed. Missing whole-account history is not
    // in `liability_differences`; real unresolved settlement still blocks here.
    let liability_recovered = pending_installations_before == 0
        && !pending_redemptions_before
        && (restore_complete
            || (coverage_complete
                && observations_resolved
                && liability_differences.is_empty()
                && reconciliation.attempted
                && reconciliation.unresolved_fills.is_empty()
                && reconciliation.unknown_open_orders.is_empty()
                && reconciliation.unattributable_trades.is_empty()
                && !kernel.has_unresolved_settlement()));
    // Preserve contrary observations even if a later balance cycle matches
    // and all local orders were unsent. Only a missing export is optional.
    let unsent_review_eligible = !restore_complete && venue_exports_absent
        && !previously_witnessed_account && !account_witness_configured
        && account.is_none() && account_source == "EXTERNAL"
        && !requires_reverse_inventory && kernel.external_order_count() == 0
        && pending_installations_before == 0 && !pending_redemptions_before
        && !kernel.has_unresolved_settlement() && expected_liability_ids.is_empty()
        && replay.last_sequence == kernel.current_sequence()
        && match &native_report {
            Some(report) => liability_recovered && report.orders.is_empty()
                && report.evidence.trades.is_empty() && report.evidence.terminals.is_empty()
                && report.evidence.close_activations.is_empty() && report.refused_cancel_opens.is_empty(),
            None => observed_trades.is_none() && terminals.is_empty() && simulator_header.is_none(),
        };
    let narrow_personal_recovery_eligible = !restore_complete
        && liability_recovered
        && pre_apply_gtc_only
        && !account_witness_configured
        && !previously_witnessed_account;
    // Only a missing per-order observation can be revisited in process.
    // Preserve the pre-application set even after a terminal report is applied.
    // A malformed, partial or conflicting collection needs cold recovery.
    // A verified native balance/history is stronger than an absent export.
    // It cannot clear a missing order, override an external pin, or prove a range.
    let native_history_matched = account_source == "NATIVE_READ_ONLY" && history_verified
        && account_witness_configured && differences == liability_differences
        && native_report.as_ref().is_some_and(|r| r.evidence.account.is_some()
            && r.issues.is_empty() && r.orders.iter().any(|o| o.state == RecoveryOrderState::Unknown));
    let order_scoped_recheck = !restore_complete && !missing_rescan
        && !requires_reverse_inventory
        && (!previously_witnessed_account && !account_witness_configured || native_history_matched)
        && pending_installations_before == 0 && !pending_redemptions_before
        && !expected_liability_set.is_empty() && coverage_complete
        && reconciliation.attempted && reconciliation.unresolved_fills.is_empty()
        && reconciliation.unattributable_trades.is_empty() && !kernel.has_unresolved_settlement()
        && native_report.as_ref().is_some_and(|report| {
            let missing: BTreeSet<_> = report.orders.iter()
                .filter(|o| o.state == RecoveryOrderState::Unknown)
                .map(|o| &o.client_order_id).collect();
            // Missing reads are eligible for *recollection*, not admission.
            // No exception for a disagreement or an observed external fill.
            let pending_sources = usize::from(matches!(report.wallet_open_inventory,
                Some(WalletOpenInventory::Unverified)))
                + usize::from(report.wallet_fill_history.as_ref().is_some_and(|doc|
                    doc.str_field("status") == Ok("UNVERIFIED")));
            pending_sources == report.issues.len()
                && report.issues.iter().all(|issue| matches!(issue.as_str(),
                    "WALLET_OPEN_INVENTORY_UNVERIFIED" | "WALLET_FILL_HISTORY_UNVERIFIED"))
                && report.orders.iter().all(|o| o.is_resolved() || o.state == RecoveryOrderState::Unknown)
                && missing.len() + pending_sources == liability_differences.len()
                && reconciliation.unknown_open_orders.iter().all(|id| missing.contains(id))
        });
    let can_recheck_personal = pre_apply_gtc_only && order_scoped_recheck
        && native_report.as_ref().is_some_and(|report| report.issues.is_empty());
    let mut open_count = 0i64;
    let mut terminal_count = 0i64;
    let mut unknown_count = 0i64;
    let mut conflict_count = 0i64;
    let mut quarantined = BTreeSet::new();
    let mut orders_json = Vec::new();
    if let Some(report) = &native_report {
        for order in &report.orders {
            match order.state {
                RecoveryOrderState::Open => open_count += 1,
                RecoveryOrderState::Terminal => terminal_count += 1,
                RecoveryOrderState::Unknown => unknown_count += 1,
                RecoveryOrderState::Conflict => {
                    conflict_count += 1;
                    quarantined.insert(&order.client_order_id);
                }
            }
            orders_json.push(order.to_json());
        }
    }
    let liability_diagnostics = Json::object()
        .set("schema", Json::str("myrmeon-liability-recovery/1"))
        .set("status", Json::str(if liability_recovered { "RECOVERED" } else { "BLOCKED" }))
        .set("complete", Json::Bool(liability_recovered))
        .set("strict_restore_complete", Json::Bool(restore_complete))
        .set("native_collector_ran", Json::Bool(native_report.is_some()))
        .set("order_coverage_complete", Json::Bool(coverage_complete))
        .set("previously_witnessed_account", Json::Bool(previously_witnessed_account))
        .set("pending_installations", Json::int(pending_installations_before as i64))
        .set("pending_prediction_redemptions", Json::Bool(pending_redemptions_before))
        .set("pre_apply_gtc_only", Json::Bool(pre_apply_gtc_only))
        .set("narrow_personal_recovery_eligible", Json::Bool(narrow_personal_recovery_eligible))
        .set("expected_order_count", Json::int(expected_liability_ids.len() as i64))
        .set("order_count", Json::int(orders_json.len() as i64))
        .set("open_count", Json::int(open_count))
        .set("terminal_count", Json::int(terminal_count))
        .set("unknown_count", Json::int(unknown_count))
        .set("conflict_count", Json::int(conflict_count))
        .set(
            "expected_order_ids",
            Json::array(expected_liability_ids.iter().map(Json::str).collect()),
        )
        .set(
            "observed_order_ids",
            Json::array(covered_ids.iter().map(Json::str).collect()),
        )
        .set(
            "issues",
            Json::array(liability_differences.iter().map(Json::str).collect()),
        )
        .set("orders", Json::array(orders_json));
    let refusal_history_complete = restore_complete && native_report.is_none()
        && history_verified && expected_liability_ids.is_empty()
        && pending_installations_before == 0 && !pending_redemptions_before
        && kernel.external_order_count() == 0 && differences.is_empty();
    let diagnostics = Json::object()
        .set("status", Json::str(if restore_complete { "RECONCILED" } else { "BLOCKED" }))
        .set("reason", Json::str(reason))
        .set("liability_recovered", Json::Bool(liability_recovered))
        // Point-in-time recovery evidence. A matching local set or a balance
        // witness cannot certify a reverse scan, even for an empty order set.
        .set("recovery_proof", Json::object()
            .set("local_order_coverage", Json::Bool(local_coverage))
            .set("account_history", Json::Bool(history_verified))
            .set("reverse_inventory", Json::Bool(native_range_covered)))
        .set("local_paper_range_covered", Json::Bool(local_range_covered))
        .set("external_order_count", Json::int(kernel.external_order_count() as i64))
        .set("liability_recovery", liability_diagnostics)
        .set("monitor_quarantine", Json::array(quarantined.into_iter().map(Json::str).collect()))
        .set("previously_witnessed_account", Json::Bool(previously_witnessed_account))
        .set("pending_installations", Json::int(pending_installations_before as i64))
        .set("pending_prediction_redemptions", Json::Bool(pending_redemptions_before))
        .set("pre_apply_gtc_only", Json::Bool(pre_apply_gtc_only))
        .set("narrow_personal_recovery_eligible", Json::Bool(narrow_personal_recovery_eligible))
        .set("order_scoped_recheck", Json::Bool(order_scoped_recheck))
        .set("can_recheck_personal", Json::Bool(can_recheck_personal))
        .set("unsent_review_eligible", Json::Bool(unsent_review_eligible))
        .set("current_epoch", Json::int(next_epoch as i64))
        .set("terminal_witnesses", Json::int(terminals.len() as i64))
        .set("paper_terminal_coverage", Json::Bool(paper_terminal_coverage))
        .set("paper_unsent_coverage", Json::Bool(paper_unsent_coverage && refusal_history_complete))
        .set("paper_mixed_coverage", Json::Bool(paper_mixed_coverage && refusal_history_complete))
        .set("account_authority", Json::str(account_source))
        .set("account_witness_configured", Json::Bool(account_witness_configured))
        .set("account_witness_digest", account.as_ref().map(|w| Json::str(Digest::of_json(w).hex())).unwrap_or(Json::Null))
        .set("account_coverage", account.as_ref().and_then(|w| w.get("coverage")).cloned().unwrap_or(Json::Null))
        .set("witness_differences", Json::array(differences.iter().map(Json::str).collect()))
        .set("reconciled_in_memory", Json::Bool(restore_complete))
        .set("correction_end", Json::int(kernel.current_sequence() as i64))
        .set("risk_before_reconciliation", prior_risk)
        .set("prior_durable_logical_ns", Json::int(prior_horizon))
        .set("account_history_floor_ns", Json::int(history_floor))
        .set("observation_utc_ns", Json::int(observed_utc_ns))
        .set("installation_logical_time", Json::object()
            .set("timeline", Json::str(timeline.as_str())).set("ticks_ns", Json::int(logical_ns)))
        .set("observation_mono_time", Json::object()
            .set("boot", Json::str(&mono.boot_namespace)).set("ticks_ns", Json::int(mono.ticks_ns)))
        .set("stream_id", Json::str(config.stream_id.clone()))
        .set("replay_through_epoch", match config.replay_through_epoch {
            Some(epoch) => Json::int(epoch as i64),
            None => Json::Null,
        })
        .set("durable_prefix", Json::int(replay.last_sequence as i64))
        .set("durable_digest", Json::str(replay.last_event_id.hex()))
        .set("semantic_digest", Json::str(replay.semantic_digest.hex()))
        .set(
            "replayed_epochs",
            Json::array(
                replay
                    .replayed_epochs
                    .iter()
                    .map(|epoch| Json::int(*epoch as i64))
                    .collect(),
            ),
        )
        .set("replayed_events", Json::int(replay.events as i64))
        .set("economic_checkpoint", Json::str(checkpoint_status))
        .set("economic_checkpoint_base", Json::int(checkpoint_base as i64))
        .set("tape_records", Json::int(reconciliation.tape_records as i64))
        .set("installed_fills", Json::int(reconciliation.installed_fills.len() as i64))
        .set(
            "unresolved_fills",
            Json::int(reconciliation.unresolved_fills.len() as i64),
        )
        .set(
            "unknown_open_orders",
            Json::int(reconciliation.unknown_open_orders.len() as i64),
        )
        .set(
            "unattributable_trades",
            Json::int(reconciliation.unattributable_trades.len() as i64),
        )
        .set("core_can_send", Json::Bool(reconciliation.core_can_send));
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    let diagnostics = match unsent {
        Some(proof) => diagnostics.set("paper_zero_prefix_order", Json::str(proof.order_id())),
        None => diagnostics,
    };
    #[cfg(feature = "controlled-usdm-history")]
    let diagnostics = match native_report.as_ref().and_then(|r| r.usdm_history.as_ref()) {
        Some(history) => diagnostics.set("usdm_history", history.clone()),
        None => diagnostics,
    };
    let diagnostics = match native_report.as_ref().and_then(|r| r.wallet_fill_history.as_ref()) {
        Some(history) => diagnostics.set("wallet_fill_history", history.clone()),
        None => diagnostics,
    };
    let diagnostics = match native_report.as_ref().and_then(|r| r.wallet_open_inventory.as_ref()) {
        Some(cut) => cut.diagnostics(diagnostics, kernel.external_order_count()),
        None => diagnostics,
    };
    let diagnostics = kernel.external_client_diagnostics(diagnostics);
    let diagnostics = match native_report.as_ref().and_then(|r| r.unmatched_client_candidates.as_ref()) {
        Some(detail) => diagnostics.set("unmatched_client_candidates", detail.clone()),
        None => diagnostics,
    };
    let diagnostics = if checkpoint_details == Json::Null { diagnostics } else {
        diagnostics.set("economic_checkpoint_details", checkpoint_details)
    };
    Ok(RecoveryOutcome {
        restore_complete,
        reason: reason.to_string(),
        durable_prefix: replay.last_sequence,
        durable_digest: replay.last_event_id,
        replay,
        reconciliation,
        diagnostics,
    })
}

pub(crate) fn restore_with_periodic_checkpoint(
    store: &crate::economic_checkpoint::Store,
    opening: &mut EconomicCore,
    next_epoch: u64,
    clock: &AuthorityClockHandle,
    account: RecoveryAccount<'_>,
) -> Result<RecoveryOutcome> {
    let mut recovered = store.recover(opening)?;
    if recovered.range.head.sequence == 0 {
        return Ok(RecoveryOutcome::blocked("NO_DURABLE_PREFIX", ReplayOutcome::default(),
            ReconciliationOutcome::not_attempted()));
    }
    if next_epoch <= recovered.range.head.epoch {
        return Err(EconError::Conflict { what: "recovery writer epoch does not supersede durable history" });
    }
    let observations = load_reconciliation_inputs(&store.recovery, account, recovered.witnessed_account);
    let mut scoped = store.recovery.clone();
    scoped.replay_through_epoch = Some(next_epoch - 1);
    let range = recovered.range;
    let replay = ReplayOutcome {
        replayed_epochs: range.epochs,
        events: range.events,
        skipped_events: 0,
        last_sequence: range.anchor.position.sequence,
        last_event_id: range.anchor.position.event_id,
        semantic_digest: Digest::of_json(&recovered.core.semantic_snapshot()),
    };
    let checkpoint_status = if recovered.fallback { "FALLBACK_PREVIOUS_GENERATION" } else if recovered.generation == 0 {
        "NONE_FULL_REPLAY"
    } else { "VERIFIED_PREFIX_AND_TAIL" };
    let outcome = reconcile_restored(&scoped, &mut recovered.core, clock, next_epoch, observations, RestoredPrefix {
        replay, prior_horizon: recovered.prior_horizon, account_horizon: recovered.prior_horizon,
        checkpoint_status: checkpoint_status.into(), checkpoint_base: recovered.base_sequence,
        checkpoint_details: Json::object()
            .set("generation", Json::int(recovered.generation as i64))
            .set("pages", Json::int(range.pages as i64))
            .set("tail_rows", Json::int(range.events as i64))
            .set("canonical_tail_bytes", Json::int(range.canonical_bytes as i64))
            .set("startup_seed", recovered.startup_seed)
            .set("identity_coverage_at_head", recovered.identity_coverage),
        native_report: None,
        previously_witnessed_account: recovered.witnessed_account,
    })?;
    *opening = recovered.core;
    Ok(outcome)
}

/// Entry point for `service.rs`: handles the first start (`current_epoch <= 1`, nothing
/// to restore) and scopes a restart to every epoch before `current_epoch`.
///
/// Call this on the freshly constructed Economic Core BEFORE the local restart STOP
/// event is produced (otherwise the core's sequence no longer starts at zero and the
/// replay prefix is rejected as a conflict). After a successful restore the service may
/// re-apply its local durable STOP state and must continue the economic sequence from
/// `outcome.durable_prefix + 1` (the Journal's epoch-crossing watermark stays monotone).
pub fn restore_economic_state<K: RecoveryKernel>(
    config: &RecoveryConfig,
    kernel: &mut K,
    current_epoch: u64,
) -> Result<RecoveryOutcome> {
    let boot = boot_namespace(&config.boot_file)
        .map_err(|error| EconError::InvalidInput(format!("recovery boot namespace: {error}")))?;
    restore_with_clock(config, kernel, current_epoch, &AuthorityClockHandle::new(boot), RecoveryAccount::TradeTapeOnly, None)
}

pub(crate) fn restore_with_clock<K: RecoveryKernel>(
    config: &RecoveryConfig,
    kernel: &mut K,
    current_epoch: u64,
    clock: &AuthorityClockHandle,
    account_source: RecoveryAccount<'_>,
    journal_head: Option<(u64, Digest)>,
) -> Result<RecoveryOutcome> {
    if current_epoch <= 1 {
        if kernel.requires_reverse_inventory() {
            return Err(EconError::Conflict { what: "reserved client history cannot be a fresh start" });
        }
        return Ok(RecoveryOutcome {
            restore_complete: true,
            reason: "FRESH_START_NO_RESTORE_REQUIRED".into(),
            durable_prefix: 0,
            durable_digest: Digest::ZERO,
            replay: ReplayOutcome::default(),
            reconciliation: ReconciliationOutcome::not_attempted(),
            diagnostics: Json::object()
                .set("status", Json::str("FRESH_START"))
                .set("reason", Json::str("FRESH_START_NO_RESTORE_REQUIRED")),
        });
    }
    let mut scoped = config.clone();
    scoped.replay_through_epoch = Some(current_epoch - 1);
    restore_prefix(&scoped, kernel, Some(current_epoch), clock, account_source, journal_head, None, None)
}

/// Native collection preserves the adapter's per-order coverage and issues.
/// Verified offline tapes continue through the separate tape probe.
pub(crate) fn restore_with_clock_collected_report<K: RecoveryKernel>(
    config: &RecoveryConfig,
    kernel: &mut K,
    current_epoch: u64,
    clock: &AuthorityClockHandle,
    account_source: RecoveryAccount<'_>,
    journal_head: Option<(u64, Digest)>,
    probe: RecoveryProbe<'_, K>,
) -> Result<RecoveryOutcome> {
    if current_epoch <= 1 {
        return restore_with_clock(config, kernel, current_epoch, clock, account_source, journal_head);
    }
    let mut scoped = config.clone();
    scoped.replay_through_epoch = Some(current_epoch - 1);
    restore_prefix(&scoped, kernel, Some(current_epoch), clock, account_source, journal_head, None, Some(probe))
}

/// Startup-only checkpoint pilot for a Service with an exclusive writer lease.
/// Ordinary generic restore remains full replay. No live path serializes Core here.
pub(crate) fn restore_with_economic_checkpoint(
    config: &RecoveryConfig, kernel: &mut EconomicCore, current_epoch: u64,
    clock: &AuthorityClockHandle, account_source: RecoveryAccount<'_>,
    journal_head: (u64, Digest), path: &Path,
) -> Result<RecoveryOutcome> {
    if current_epoch <= 1 { return Err(EconError::Conflict { what: "economic checkpoint only for restart" }); }
    let mut scoped = config.clone();
    scoped.replay_through_epoch = Some(current_epoch - 1);
    restore_prefix(&scoped, kernel, Some(current_epoch), clock, account_source, Some(journal_head), Some(path), None)
}

// -----------------------------------------------------------------------------------
// Strategy private state: EQUIVALENT_RESTORE / APPROVED_REINITIALIZATION / UNRECOVERABLE
// -----------------------------------------------------------------------------------
//
// Economic replay proves the *economic* state. It says nothing about a strategy worker's
// private state (indicator history, warmup/init progress, last applied market sequence) or
// about the decision cursor the worker believes it has already applied. Those are separate
// proofs (see [`RecoveryProofs`]); recovery must never pretend one implies another.
//
// The worker private state is restored only in one of three explicit modes:
//
// - `EQUIVALENT_RESTORE`: the persisted private-state document is byte-verified, belongs to
//   the same strategy instance + installed manifest digest + expected state schema, and its
//   `accepted_cursor` equals the Economic Core's accepted decision cursor. Warmup/init
//   progress is preserved exactly as persisted; recovery does not re-run or reset warmup.
// - `APPROVED_REINITIALIZATION`: a state is missing/unreadable/mismatched, but an explicit
//   approval reference authorizes rebuilding it. Warmup is reset on purpose (and recorded),
//   and the worker cursor is set to the Core's accepted decision cursor - never a silent 0.
// - `UNRECOVERABLE`: anything else. The strategy stays blocked; there is no silent
//   cursor=0 fallback and no "recovered" claim from an unverified private state.

/// Identity of the last decision the Economic Core accepted (the `accepted_cursor` carried by
/// a `DecisionReceipt`). A worker private state can only be restored EQUIVALENT at exactly
/// this cursor: otherwise the worker may re-apply or skip decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct CoreAcceptedDecisionCursor(pub u64);

impl CoreAcceptedDecisionCursor {
    pub fn value(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for CoreAcceptedDecisionCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// How the restored strategy state is allowed to be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyStateMode {
    /// Byte-verified equivalent private state at the exact Core accepted decision cursor.
    EquivalentRestore,
    /// Explicit, approval-authorized rebuild; warmup/init semantics are deliberately reset.
    ApprovedReinitialization,
    /// No safe restore: the strategy must stay blocked (never cursor=0 silently).
    Unrecoverable,
}

impl StrategyStateMode {
    pub fn as_str(self) -> &'static str {
        match self {
            StrategyStateMode::EquivalentRestore => "EQUIVALENT_RESTORE",
            StrategyStateMode::ApprovedReinitialization => "APPROVED_REINITIALIZATION",
            StrategyStateMode::Unrecoverable => "UNRECOVERABLE",
        }
    }
}

/// What happens to the strategy's warmup/initialization progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmupDisposition {
    /// The exact persisted progress is restored; recovery must not change it.
    Preserved { samples: u64 },
    /// Explicit approved reinitialization resets warmup; the prior progress is recorded.
    ResetForApprovedReinitialization { previous_samples: u64 },
    /// Blocked: warmup semantics are not silently changed.
    Blocked { previous_samples: u64 },
}

impl WarmupDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            WarmupDisposition::Preserved { .. } => "PRESERVED",
            WarmupDisposition::ResetForApprovedReinitialization { .. } => {
                "RESET_FOR_APPROVED_REINITIALIZATION"
            }
            WarmupDisposition::Blocked { .. } => "BLOCKED",
        }
    }

    pub fn samples(self) -> u64 {
        match self {
            WarmupDisposition::Preserved { samples } => samples,
            WarmupDisposition::ResetForApprovedReinitialization { previous_samples } => {
                previous_samples
            }
            WarmupDisposition::Blocked { previous_samples } => previous_samples,
        }
    }
}

/// Whether the persisted worker decision cursor corresponds to the Core accepted cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorDisposition {
    Corresponded { cursor: u64 },
    /// Explicit approved reinitialization: the cursor is set to the Core value (not 0); both
    /// the persisted and the new value are recorded.
    ResetForApprovedReinitialization { persisted: Option<u64>, core: u64 },
    /// Unproven correspondence: the worker cannot know which decisions were already applied.
    Mismatch { persisted: u64, core: u64 },
    Missing,
}

impl CursorDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            CursorDisposition::Corresponded { .. } => "CORRESPONDED",
            CursorDisposition::ResetForApprovedReinitialization { .. } => {
                "RESET_FOR_APPROVED_REINITIALIZATION"
            }
            CursorDisposition::Mismatch { .. } => "MISMATCH",
            CursorDisposition::Missing => "MISSING",
        }
    }
}

/// Whether the private state can be attributed to the installed strategy artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestIdentity {
    /// Persisted manifest digest equals the installed manifest digest.
    Proven,
    /// The persisted document carries no manifest identity (legacy raw snapshot).
    Unproven,
    Mismatch { persisted: Digest, installed: Digest },
}

/// Persisted strategy private state exactly as the Worker stored it.
///
/// The preferred durable form is the envelope produced by [`to_envelope_json`] (it carries
/// the strategy identity, installed manifest digest and a state digest). A legacy raw
/// `WorkerState::to_bytes` snapshot can still be inspected, but its manifest identity is
/// `Unproven` and therefore not sufficient for an EQUIVALENT_RESTORE by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyPrivateState {
    pub strategy_instance: String,
    pub manifest_digest: Option<Digest>,
    pub state_schema: String,
    pub state_digest: Digest,
    pub warmup_samples: u64,
    pub accepted_cursor: u64,
    pub raw_state: Vec<u8>,
}

impl StrategyPrivateState {
    /// Parse the durable envelope written by the Worker: manifest/strategy identity, state
    /// schema, warmup progress, accepted cursor, state digest and the raw snapshot bytes.
    pub fn from_envelope_json(value: &Json) -> Result<StrategyPrivateState> {
        let raw_hex = value.str_field("state_bytes")?;
        let raw_state = decode_hex(raw_hex).ok_or_else(|| {
            EconError::InvalidJson("strategy private state has invalid state_bytes hex".into())
        })?;
        Self::from_metadata_and_raw(value, raw_state)
    }

    pub(crate) fn from_metadata_and_raw(value: &Json, raw_state: Vec<u8>) -> Result<StrategyPrivateState> {
        let declared_digest = Digest::parse_hex(value.str_field("state_digest")?)?;
        let computed = Digest::of(&raw_state);
        if declared_digest != computed {
            return Err(EconError::InvalidInput(format!(
                "strategy private state digest mismatch: declared {}, computed {}",
                declared_digest.hex(),
                computed.hex()
            )));
        }
        Ok(StrategyPrivateState {
            strategy_instance: value.str_field("strategy_instance")?.to_string(),
            manifest_digest: Some(Digest::parse_hex(value.str_field("manifest_digest")?)?),
            state_schema: value.str_field("state_schema")?.to_string(),
            state_digest: declared_digest,
            warmup_samples: value.uint_field("warmup_samples")?,
            accepted_cursor: value.uint_field("accepted_cursor")?,
            raw_state,
        })
    }

    pub fn to_envelope_json(&self) -> Json {
        self.to_metadata_json().set("state_bytes", Json::str(encode_hex(&self.raw_state)))
    }

    pub(crate) fn to_metadata_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-worker-private-state/1"))
            .set(
                "strategy_instance",
                Json::str(self.strategy_instance.clone()),
            )
            .set(
                "manifest_digest",
                match self.manifest_digest {
                    Some(digest) => Json::str(digest.hex()),
                    None => Json::Null,
                },
            )
            .set("state_schema", Json::str(self.state_schema.clone()))
            .set("state_digest", Json::str(self.state_digest.hex()))
            .set("warmup_samples", Json::int(self.warmup_samples as i64))
            .set("accepted_cursor", Json::int(self.accepted_cursor as i64))
    }

    /// Parse a legacy raw worker snapshot (`WorkerState::to_bytes` JSON). The state digest is
    /// computed over the exact persisted bytes; manifest identity is `Unproven`.
    pub fn from_worker_snapshot(
        bytes: &[u8],
        strategy_instance: &str,
    ) -> Result<StrategyPrivateState> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| EconError::InvalidJson("worker snapshot is not UTF-8".into()))?;
        let value = Json::parse(text)?;
        Ok(StrategyPrivateState {
            strategy_instance: strategy_instance.to_string(),
            manifest_digest: None,
            state_schema: value.str_field("schema")?.to_string(),
            state_digest: Digest::of(bytes),
            warmup_samples: value.int_field("samples")? as u64,
            accepted_cursor: value.int_field("accepted_cursor")? as u64,
            raw_state: bytes.to_vec(),
        })
    }
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 15) as usize] as char);
    }
    out
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = (bytes[index] as char).to_digit(16)?;
        let low = (bytes[index + 1] as char).to_digit(16)?;
        out.push(((high << 4) | low) as u8);
        index += 2;
    }
    Some(out)
}

/// What the recovery driver found on disk for the strategy private state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistedStrategyState {
    Present(StrategyPrivateState),
    /// No state file exists (or the state store was erased).
    Missing,
    /// A state file exists but is unreadable/does not verify.
    Unreadable { reason: String },
}

/// All inputs of the private-state restore decision. The Economic Core cursor is supplied by
/// the economic restore (not inferred from the worker snapshot).
#[derive(Debug, Clone)]
pub struct StrategyStateInput {
    pub strategy_instance: String,
    pub installed_manifest_digest: Digest,
    pub expected_state_schema: String,
    pub persisted: PersistedStrategyState,
    pub core_accepted_decision_cursor: CoreAcceptedDecisionCursor,
    /// Explicit operator/architecture approval for rebuilding a missing or non-equivalent
    /// private state. `None` means only a fully proven EQUIVALENT_RESTORE is acceptable.
    pub approved_reinitialization: Option<String>,
}

/// The private-state restore decision with its separate warmup/cursor dispositions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyStateDecision {
    pub mode: StrategyStateMode,
    pub reason: String,
    pub manifest_identity: ManifestIdentity,
    pub warmup: WarmupDisposition,
    pub cursor: CursorDisposition,
    /// `Some` only for EQUIVALENT_RESTORE: the verified document to hand to the worker.
    pub restored_state: Option<StrategyPrivateState>,
    /// Approval reference actually used (APPROVED_REINITIALIZATION only).
    pub approval_ref: Option<String>,
    /// What the caller must send/show for an approved reinitialization.
    pub required_approval_ref: Option<String>,
}

impl StrategyStateDecision {
    pub fn is_equivalent(&self) -> bool {
        self.mode == StrategyStateMode::EquivalentRestore
    }

    pub fn is_approved_reinitialization(&self) -> bool {
        self.mode == StrategyStateMode::ApprovedReinitialization
    }

    pub fn is_unrecoverable(&self) -> bool {
        self.mode == StrategyStateMode::Unrecoverable
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("mode", Json::str(self.mode.as_str()))
            .set("reason", Json::str(self.reason.clone()))
            .set(
                "manifest_identity",
                match self.manifest_identity {
                    ManifestIdentity::Proven => Json::str("PROVEN"),
                    ManifestIdentity::Unproven => Json::str("UNPROVEN"),
                    ManifestIdentity::Mismatch { persisted, installed } => Json::object()
                        .set("status", Json::str("MISMATCH"))
                        .set("persisted", Json::str(persisted.hex()))
                        .set("installed", Json::str(installed.hex())),
                },
            )
            .set("warmup", Json::str(self.warmup.as_str()))
            .set(
                "warmup_samples",
                Json::int(self.warmup.samples() as i64),
            )
            .set("cursor", Json::str(self.cursor.as_str()))
            .set(
                "cursor_values",
                match self.cursor {
                    CursorDisposition::Corresponded { cursor } => Json::object()
                        .set("persisted", Json::int(cursor as i64))
                        .set("core", Json::int(cursor as i64)),
                    CursorDisposition::ResetForApprovedReinitialization { persisted, core } => {
                        Json::object()
                            .set(
                                "persisted",
                                match persisted {
                                    Some(value) => Json::int(value as i64),
                                    None => Json::Null,
                                },
                            )
                            .set("core", Json::int(core as i64))
                    }
                    CursorDisposition::Mismatch { persisted, core } => Json::object()
                        .set("persisted", Json::int(persisted as i64))
                        .set("core", Json::int(core as i64)),
                    CursorDisposition::Missing => Json::Null,
                },
            )
            .set(
                "approval_ref",
                match &self.approval_ref {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "state_digest",
                match &self.restored_state {
                    Some(state) => Json::str(state.state_digest.hex()),
                    None => Json::Null,
                },
            )
    }
}

fn approved_reinitialization(
    input: &StrategyStateInput,
    reason: &str,
    manifest_identity: ManifestIdentity,
    previous_samples: u64,
    persisted_cursor: Option<u64>,
) -> StrategyStateDecision {
    let approval_ref = input
        .approved_reinitialization
        .clone()
        .expect("approved_reinitialization requires an approval reference");
    StrategyStateDecision {
        mode: StrategyStateMode::ApprovedReinitialization,
        reason: format!("{reason}_APPROVED_REINITIALIZATION"),
        manifest_identity,
        warmup: WarmupDisposition::ResetForApprovedReinitialization {
            previous_samples,
        },
        cursor: CursorDisposition::ResetForApprovedReinitialization {
            persisted: persisted_cursor,
            core: input.core_accepted_decision_cursor.value(),
        },
        restored_state: None,
        approval_ref: Some(approval_ref),
        required_approval_ref: None,
    }
}

fn unrecoverable(
    reason: &str,
    manifest_identity: ManifestIdentity,
    previous_samples: u64,
    cursor: CursorDisposition,
) -> StrategyStateDecision {
    StrategyStateDecision {
        mode: StrategyStateMode::Unrecoverable,
        reason: reason.to_string(),
        manifest_identity,
        warmup: WarmupDisposition::Blocked { previous_samples },
        cursor,
        restored_state: None,
        approval_ref: None,
        required_approval_ref: Some("strategy-private-state-reinitialization".into()),
    }
}

/// Classify a persisted strategy private state into exactly one of the three restore modes.
///
/// There is deliberately no "default to a fresh state" branch: a missing, unreadable,
/// manifest-mismatched or cursor-mismatched state is UNRECOVERABLE unless the caller supplies
/// an explicit reinitialization approval, in which case the warmup reset and the cursor reset
/// are recorded as such (the cursor becomes the Core accepted cursor, never a silent 0).
pub fn classify_strategy_state(input: &StrategyStateInput) -> StrategyStateDecision {
    let core_cursor = input.core_accepted_decision_cursor;
    let approved = input.approved_reinitialization.is_some();
    let persisted = match &input.persisted {
        PersistedStrategyState::Present(state) => state,
        PersistedStrategyState::Missing => {
            return if approved {
                approved_reinitialization(
                    input,
                    "MISSING_STRATEGY_PRIVATE_STATE",
                    ManifestIdentity::Unproven,
                    0,
                    None,
                )
            } else {
                unrecoverable(
                    "MISSING_STRATEGY_PRIVATE_STATE",
                    ManifestIdentity::Unproven,
                    0,
                    CursorDisposition::Missing,
                )
            };
        }
        PersistedStrategyState::Unreadable { reason: _ } => {
            return if approved {
                approved_reinitialization(
                    input,
                    "STRATEGY_PRIVATE_STATE_UNREADABLE",
                    ManifestIdentity::Unproven,
                    0,
                    None,
                )
            } else {
                unrecoverable(
                    "STRATEGY_PRIVATE_STATE_UNREADABLE",
                    ManifestIdentity::Unproven,
                    0,
                    CursorDisposition::Missing,
                )
            };
        }
    };
    // Identity first: a state from another strategy/manifest/schema cannot be interpreted.
    if persisted.strategy_instance != input.strategy_instance {
        return if approved {
            approved_reinitialization(
                input,
                "STRATEGY_INSTANCE_MISMATCH",
                ManifestIdentity::Unproven,
                persisted.warmup_samples,
                Some(persisted.accepted_cursor),
            )
        } else {
            unrecoverable(
                "STRATEGY_INSTANCE_MISMATCH",
                ManifestIdentity::Unproven,
                persisted.warmup_samples,
                CursorDisposition::Mismatch {
                    persisted: persisted.accepted_cursor,
                    core: core_cursor.value(),
                },
            )
        };
    }
    let manifest_identity = match persisted.manifest_digest {
        Some(persisted_digest) if persisted_digest == input.installed_manifest_digest => {
            ManifestIdentity::Proven
        }
        Some(persisted_digest) => {
            let manifest_identity = ManifestIdentity::Mismatch {
                persisted: persisted_digest,
                installed: input.installed_manifest_digest,
            };
            return if approved {
                approved_reinitialization(
                    input,
                    "STRATEGY_MANIFEST_MISMATCH",
                    manifest_identity,
                    persisted.warmup_samples,
                    Some(persisted.accepted_cursor),
                )
            } else {
                unrecoverable(
                    "STRATEGY_MANIFEST_MISMATCH",
                    manifest_identity,
                    persisted.warmup_samples,
                    CursorDisposition::Mismatch {
                        persisted: persisted.accepted_cursor,
                        core: core_cursor.value(),
                    },
                )
            };
        }
        None => ManifestIdentity::Unproven,
    };
    if manifest_identity == ManifestIdentity::Unproven {
        return if approved {
            approved_reinitialization(
                input,
                "STRATEGY_MANIFEST_IDENTITY_UNPROVEN",
                manifest_identity,
                persisted.warmup_samples,
                Some(persisted.accepted_cursor),
            )
        } else {
            unrecoverable(
                "STRATEGY_MANIFEST_IDENTITY_UNPROVEN",
                manifest_identity,
                persisted.warmup_samples,
                CursorDisposition::Mismatch {
                    persisted: persisted.accepted_cursor,
                    core: core_cursor.value(),
                },
            )
        };
    }
    if persisted.state_schema != input.expected_state_schema {
        return if approved {
            approved_reinitialization(
                input,
                "STRATEGY_STATE_SCHEMA_MISMATCH",
                manifest_identity,
                persisted.warmup_samples,
                Some(persisted.accepted_cursor),
            )
        } else {
            unrecoverable(
                "STRATEGY_STATE_SCHEMA_MISMATCH",
                manifest_identity,
                persisted.warmup_samples,
                CursorDisposition::Mismatch {
                    persisted: persisted.accepted_cursor,
                    core: core_cursor.value(),
                },
            )
        };
    }
    // CoreAcceptedDecisionCursor correspondence: strict equality, no re-processing and no
    // skipped decisions. A non-equivalent cursor needs an explicit approved reinitialization.
    if persisted.accepted_cursor != core_cursor.value() {
        let cursor = CursorDisposition::Mismatch {
            persisted: persisted.accepted_cursor,
            core: core_cursor.value(),
        };
        return if approved {
            approved_reinitialization(
                input,
                "CORE_ACCEPTED_DECISION_CURSOR_MISMATCH",
                manifest_identity,
                persisted.warmup_samples,
                Some(persisted.accepted_cursor),
            )
        } else {
            unrecoverable(
                "CORE_ACCEPTED_DECISION_CURSOR_MISMATCH",
                manifest_identity,
                persisted.warmup_samples,
                cursor,
            )
        };
    }
    StrategyStateDecision {
        mode: StrategyStateMode::EquivalentRestore,
        reason: "PRIVATE_STATE_EQUIVALENT_AT_CORE_ACCEPTED_DECISION_CURSOR".into(),
        manifest_identity,
        warmup: WarmupDisposition::Preserved {
            samples: persisted.warmup_samples,
        },
        cursor: CursorDisposition::Corresponded {
            cursor: persisted.accepted_cursor,
        },
        restored_state: Some(persisted.clone()),
        approval_ref: None,
        required_approval_ref: None,
    }
}

// -----------------------------------------------------------------------------------
// Separate recovery proofs
// -----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofStatus {
    Verified,
    Blocked,
}

impl ProofStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProofStatus::Verified => "VERIFIED",
            ProofStatus::Blocked => "BLOCKED",
        }
    }
}

/// One independent proof. Recovery never claims one proof from another: the economic state,
/// the sending authority, the strategy private state and the market-source continuity are
/// checked by different owners and reported separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryProof {
    pub proof: &'static str,
    pub status: ProofStatus,
    pub reason: String,
}

impl RecoveryProof {
    fn verified(proof: &'static str, reason: impl Into<String>) -> RecoveryProof {
        RecoveryProof {
            proof,
            status: ProofStatus::Verified,
            reason: reason.into(),
        }
    }

    fn blocked(proof: &'static str, reason: impl Into<String>) -> RecoveryProof {
        RecoveryProof {
            proof,
            status: ProofStatus::Blocked,
            reason: reason.into(),
        }
    }
}

/// Caller-observed sending-authority state. The economic restore must not infer it.
#[derive(Debug, Clone, Default)]
pub struct SendingAuthorityEvidence {
    pub previous_generation_revoked: bool,
    pub durable_stop_checked: bool,
    pub control_intact: bool,
    pub unresolved_unknown_orders: usize,
}

/// Caller-observed market-source continuity. Separate from the economic recovery.
#[derive(Debug, Clone, Default)]
pub struct MarketSourceEvidence {
    pub reader_session_proved: bool,
    pub source_generation_continuous: bool,
    pub gap: bool,
}

/// The four independent proofs a restarted service reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryProofs {
    pub economic_state: RecoveryProof,
    pub sending_authority: RecoveryProof,
    pub strategy_state: RecoveryProof,
    pub market_source_continuity: RecoveryProof,
    /// True when the fully proven strategy state is byte-equivalent (not a reinit).
    pub strategy_equivalent: bool,
}

impl RecoveryProofs {
    /// Economic responsibility can be reconstructed and new risk accounting is safe.
    pub fn economic_ready(&self) -> bool {
        self.economic_state.status == ProofStatus::Verified
    }

    /// Strategy decisions may be produced again (equivalent or explicitly approved reinit).
    pub fn strategy_ready(&self) -> bool {
        self.strategy_state.status == ProofStatus::Verified
    }

    /// New sending authority may be installed only when all of economic state, sending
    /// authority and strategy state are independently verified.
    pub fn trading_allowed(&self) -> bool {
        self.economic_ready() && self.strategy_ready()
            && self.sending_authority.status == ProofStatus::Verified
    }

    /// Automatic ordinary-restart activation additionally requires proven market-source
    /// continuity: the strategy must be able to consume a trusted new market frontier.
    pub fn auto_activation_allowed(&self) -> bool {
        self.trading_allowed() && self.market_source_continuity.status == ProofStatus::Verified
    }

    pub fn blockers(&self) -> Vec<String> {
        let mut blockers = Vec::new();
        for proof in [
            &self.economic_state,
            &self.sending_authority,
            &self.strategy_state,
            &self.market_source_continuity,
        ] {
            if proof.status == ProofStatus::Blocked {
                blockers.push(format!("{}:{}", proof.proof, proof.reason));
            }
        }
        blockers
    }

    pub fn to_json(&self) -> Json {
        let proof_json = |proof: &RecoveryProof| {
            Json::object()
                .set("status", Json::str(proof.status.as_str()))
                .set("reason", Json::str(proof.reason.clone()))
        };
        Json::object()
            .set("economic_state", proof_json(&self.economic_state))
            .set("sending_authority", proof_json(&self.sending_authority))
            .set("strategy_state", proof_json(&self.strategy_state))
            .set(
                "market_source_continuity",
                proof_json(&self.market_source_continuity),
            )
            .set("strategy_equivalent", Json::Bool(self.strategy_equivalent))
            .set("economic_ready", Json::Bool(self.economic_ready()))
            .set("strategy_ready", Json::Bool(self.strategy_ready()))
            .set("trading_allowed", Json::Bool(self.trading_allowed()))
            .set(
                "auto_activation_allowed",
                Json::Bool(self.auto_activation_allowed()),
            )
            .set(
                "blockers",
                Json::array(
                    self.blockers()
                        .into_iter()
                        .map(Json::str)
                        .collect(),
                ),
            )
    }
}

/// Assemble the four independent proofs from the economic restore outcome, the classified
/// strategy private state and the caller-observed sending-authority/market evidence.
pub fn assemble_recovery_proofs(
    economic: &RecoveryOutcome,
    strategy: &StrategyStateDecision,
    sending: &SendingAuthorityEvidence,
    market: &MarketSourceEvidence,
) -> RecoveryProofs {
    let economic_state = if economic.restore_complete {
        RecoveryProof::verified("economic_state", economic.reason.clone())
    } else {
        RecoveryProof::blocked("economic_state", economic.reason.clone())
    };
    let strategy_state = match strategy.mode {
        StrategyStateMode::EquivalentRestore => {
            RecoveryProof::verified("strategy_state", strategy.reason.clone())
        }
        StrategyStateMode::ApprovedReinitialization => RecoveryProof::verified(
            "strategy_state",
            format!(
                "{} approval={}",
                strategy.reason,
                strategy.approval_ref.clone().unwrap_or_default()
            ),
        ),
        StrategyStateMode::Unrecoverable => {
            RecoveryProof::blocked("strategy_state", strategy.reason.clone())
        }
    };
    let sending_authority = if sending.previous_generation_revoked
        && sending.durable_stop_checked
        && sending.control_intact
        && sending.unresolved_unknown_orders == 0
    {
        RecoveryProof::verified(
            "sending_authority",
            "old sending generation revoked, durable STOP checked, control intact, no unresolved UNKNOWN orders",
        )
    } else {
        RecoveryProof::blocked(
            "sending_authority",
            format!(
                "previous_generation_revoked={} durable_stop_checked={} control_intact={} unresolved_unknown_orders={}",
                sending.previous_generation_revoked,
                sending.durable_stop_checked,
                sending.control_intact,
                sending.unresolved_unknown_orders
            ),
        )
    };
    let market_source_continuity = if market.reader_session_proved
        && market.source_generation_continuous
        && !market.gap
    {
        RecoveryProof::verified(
            "market_source_continuity",
            "trusted reader session and continuous source generation",
        )
    } else {
        RecoveryProof::blocked(
            "market_source_continuity",
            format!(
                "reader_session_proved={} source_generation_continuous={} gap={}",
                market.reader_session_proved, market.source_generation_continuous, market.gap
            ),
        )
    };
    RecoveryProofs {
        economic_state,
        sending_authority,
        strategy_state,
        market_source_continuity,
        strategy_equivalent: strategy.mode == StrategyStateMode::EquivalentRestore,
    }
}

#[cfg(all(test, feature = "polymarket-native"))]
pub(crate) use tests::native_outcome as reconcile_fixture_report;

#[cfg(all(test, feature = "capital-controlled-fixtures"))]
pub(crate) use tests::native_outcome;

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::event::{
        Action, ApprovedOrderRef, DecisionProposal, DomainEventType, VenueReport, VenueReportKind,
    };
    use myrmeon_core::fixed::Bps;
    use myrmeon_core::ids::{
        AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, InstrumentId, LogicalOrderId,
        LogicalRunId, Mode, Product, RiskDomainId, ScopeId, StrategyId, TriggerKey, VenueId,
    };
    use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::{SystemTime, UNIX_EPOCH};

    mod gateway_recovery_checks { include!("recovery_gateway_tests.rs"); }
    mod paging_checks { include!("recovery/paging_tests.rs"); }
    mod terminal_checks { include!("recovery/terminal_tests.rs"); }
    mod paper_terminal_checks { include!("recovery/paper_terminal_tests.rs"); }
    mod pending_cycle_checks {
        include!("recovery/paper_pending_cycle_tests.rs");
        include!("recovery/paper_settlement_split_tests.rs");
        include!("recovery/paper_settlement_sim_tests.rs");
    }
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    mod empty_spot_checks { include!("recovery/empty_spot_tests.rs"); }
    const DOMAIN: &str = "recovery-risk-test";

    fn test_timeline() -> TimelineId {
        TimelineId::new("tl-recovery-test").unwrap()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!(
                "myrmeon-recovery-{}-{}-{}",
                std::process::id(),
                name,
                nanos
            ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn issue_event(
        sequence: u64,
        epoch: u64,
        event_type: DomainEventType,
        payload: Json,
        order_ref: Option<LogicalOrderId>,
    ) -> DomainEvent {
        DomainEvent::issue(
            RiskDomainId::new(DOMAIN).unwrap(),
            epoch,
            sequence,
            event_type,
            payload,
            order_ref,
            None,
            None,
            None,
            LogicalRunId::new("run-recovery-test").unwrap(),
            1,
            sequence,
            Vec::new(),
            LogicalTime::new(test_timeline(), sequence as i64 * 1_000),
            MonoTime::new("boot-test", sequence as i64 * 1_000),
            "recovery-test",
        )
    }

    fn order_installed(sequence: u64, epoch: u64, client: &str, order_byte: u8) -> DomainEvent {
        issue_event(
            sequence,
            epoch,
            DomainEventType::OrderInstalled,
            Json::object().set("client_order_id", Json::str(client)),
            Some(LogicalOrderId(Digest::from_bytes([order_byte; 32]))),
        )
    }

    fn fill_applied(
        sequence: u64,
        epoch: u64,
        client: &str,
        native_trade_id: &str,
        order_byte: u8,
    ) -> DomainEvent {
        issue_event(
            sequence,
            epoch,
            DomainEventType::FillApplied,
            Json::object()
                .set("client_order_id", Json::str(client))
                .set("native_trade_id", Json::str(native_trade_id)),
            Some(LogicalOrderId(Digest::from_bytes([order_byte; 32]))),
        )
    }

    fn captured_prefix() -> Vec<DurableEpoch> {
        let events = vec![
            issue_event(
                1,
                1,
                DomainEventType::DecisionAccepted,
                Json::object().set("decision_key", Json::str("dk-1")),
                None,
            ),
            order_installed(2, 1, "ns-1", 1),
            fill_applied(3, 1, "ns-1", "simt1", 1),
            issue_event(
                4,
                1,
                DomainEventType::OrderTerminal,
                Json::object().set("state", Json::str("FILLED")),
                Some(LogicalOrderId(Digest::from_bytes([1; 32]))),
            ),
        ];
        let durable_digest = events.last().unwrap().event_id;
        vec![DurableEpoch {
            epoch: 1,
            durable_prefix: events.len() as u64,
            durable_digest,
            events,
        }]
    }

    fn open_order_prefix(epoch: u64) -> DurableEpoch {
        let events = vec![order_installed(1, epoch, "ns-open", 7)];
        let durable_digest = events.last().unwrap().event_id;
        DurableEpoch {
            epoch,
            durable_prefix: 1,
            durable_digest,
            events,
        }
    }

    /// R02 captured durable stream: epoch 1 durably ends at absolute sequence 3, epoch 2
    /// continues at 4 and ends at absolute sequence 6.
    fn two_epoch_prefix() -> Vec<DurableEpoch> {
        let epoch_one = vec![
            issue_event(
                1,
                1,
                DomainEventType::DecisionAccepted,
                Json::object().set("decision_key", Json::str("dk-epoch-1")),
                None,
            ),
            order_installed(2, 1, "ns-1", 1),
            fill_applied(3, 1, "ns-1", "simt1", 1),
        ];
        let epoch_two = vec![
            issue_event(
                4,
                2,
                DomainEventType::OrderTerminal,
                Json::object().set("state", Json::str("FILLED")),
                Some(LogicalOrderId(Digest::from_bytes([1; 32]))),
            ),
            order_installed(5, 2, "ns-2", 2),
            fill_applied(6, 2, "ns-2", "simt2", 2),
        ];
        let first_digest = epoch_one.last().unwrap().event_id;
        let second_digest = epoch_two.last().unwrap().event_id;
        vec![
            DurableEpoch {
                epoch: 1,
                durable_prefix: 3,
                durable_digest: first_digest,
                events: epoch_one,
            },
            DurableEpoch {
                epoch: 2,
                durable_prefix: 6,
                durable_digest: second_digest,
                events: epoch_two,
            },
        ]
    }

    /// A third runtime generation continuing the same absolute stream at 7..8.
    fn three_epoch_prefix() -> Vec<DurableEpoch> {
        let mut epochs = two_epoch_prefix();
        let epoch_three = vec![
            issue_event(
                7,
                3,
                DomainEventType::StopEffective,
                Json::object().set("reason", Json::str("operator")),
                None,
            ),
            issue_event(
                8,
                3,
                DomainEventType::DecisionRejected,
                Json::object().set("code", Json::str("STOP_EFFECTIVE")),
                None,
            ),
        ];
        let digest = epoch_three.last().unwrap().event_id;
        epochs.push(DurableEpoch {
            epoch: 3,
            durable_prefix: 8,
            durable_digest: digest,
            events: epoch_three,
        });
        epochs
    }

    /// Mock kernel with the same *contract* as the Economic Core adapter: idempotent
    /// replay keyed by sequence+event_id, deterministic semantic state and observed-fill
    /// installation without fabricated orders.
    #[derive(Default)]
    struct MockKernel {
        applied: BTreeMap<u64, Digest>,
        all_orders: BTreeMap<String, LogicalOrderId>,
        open_orders: BTreeSet<String>,
        fills: BTreeSet<String>,
        stopped: bool,
        replay_calls: usize,
        pending_installs: usize,
        pending_redemptions: bool,
        gtc_only: bool,
    }

    impl MockKernel {
        fn digest(&self) -> Digest {
            Digest::of_json(&self.semantic_state_json())
        }
    }

    impl RecoveryKernel for MockKernel {
        // The mock only represents known, open client ids. It has no OMS
        // bindings or economic events to repair. Real ACK tests use Core.
        fn reconcile_native_open(&mut self, batch: &mut RecoveryOpenOrders<'_>, _: &LogicalTime, _: &MonoTime) {
            for row in &batch.report.orders {
                // The hook receives the entire batch for collision detection.
                // This mock only verifies OPEN. Retain UNKNOWN and CONFLICT as supplied.
                if row.state != RecoveryOrderState::Open { continue; }
                if !self.open_orders.contains(&row.client_order_id) || !row.is_resolved()
                    || row.venue_order_id.as_deref() != Some("0x01") {
                    batch.refused.insert(row.client_order_id.clone(), "mock OPEN evidence not verified");
                }
            }
        }

        fn replay_event(&mut self, event: &DomainEvent) -> Result<()> {
            self.replay_calls += 1;
            if let Some(existing) = self.applied.get(&event.sequence) {
                if existing == &event.event_id {
                    return Ok(());
                }
                return Err(EconError::DuplicateConflict {
                    key: format!("sequence {}", event.sequence),
                });
            }
            match event.event_type {
                DomainEventType::OrderInstalled => {
                    let client = event.payload.str_field("client_order_id")?.to_string();
                    let order_id = event.order_ref.ok_or_else(|| {
                        EconError::InvalidInput("installed order without order_ref".into())
                    })?;
                    self.all_orders.insert(client.clone(), order_id);
                    self.open_orders.insert(client);
                }
                DomainEventType::FillApplied => {
                    let client = event.payload.str_field("client_order_id")?.to_string();
                    let native_trade_id =
                        event.payload.str_field("native_trade_id")?.to_string();
                    self.fills.insert(native_trade_id);
                    self.open_orders.remove(&client);
                }
                DomainEventType::OrderTerminal => {
                    if let Some(order_id) = event.order_ref {
                        let client = self
                            .all_orders
                            .iter()
                            .find(|(_, order)| **order == order_id)
                            .map(|(client, _)| client.clone());
                        if let Some(client) = client {
                            self.open_orders.remove(&client);
                        }
                    }
                }
                DomainEventType::StopEffective => self.stopped = true,
                _ => {}
            }
            self.applied.insert(event.sequence, event.event_id);
            Ok(())
        }

        fn semantic_state_json(&self) -> Json {
            Json::object()
                .set("applied", Json::int(self.applied.len() as i64))
                .set(
                    "last_sequence",
                    Json::int(self.applied.keys().last().copied().unwrap_or(0) as i64),
                )
                .set(
                    "fills",
                    Json::array(
                        self.fills
                            .iter()
                            .map(|fill| Json::str(fill.clone()))
                            .collect(),
                    ),
                )
                .set(
                    "open_orders",
                    Json::array(
                        self.open_orders
                            .iter()
                            .map(|client| Json::str(client.clone()))
                            .collect(),
                    ),
                )
                .set("stopped", Json::Bool(self.stopped))
        }

        fn open_client_order_ids(&self) -> Vec<String> {
            self.open_orders.iter().cloned().collect()
        }

        fn pending_recovery_installations(&self) -> usize {
            self.pending_installs
        }

        fn pending_recovery_redemptions(&self) -> bool {
            self.pending_redemptions
        }

        fn recovery_obligations_gtc_only(&self) -> bool {
            self.gtc_only
        }

        fn last_event_id(&self) -> Option<Digest> {
            self.applied.values().last().copied()
        }

        fn current_sequence(&self) -> u64 {
            self.applied.keys().last().copied().unwrap_or(0)
        }

        fn reconcile_observed(
            &mut self,
            observed: &ObservedVenueState,
            _logical: &LogicalTime,
            _mono: &MonoTime,
        ) -> Result<ReconcileReport> {
            let mut report = ReconcileReport {
                can_send: false,
                installed_fills: Vec::new(),
                unresolved_fills: Vec::new(),
                unknown_open_orders: Vec::new(),
                unattributable_trades: Vec::new(),
            };
            for trade in &observed.trades {
                if self.fills.contains(&trade.native_trade_id) {
                    continue;
                }
                if self.all_orders.contains_key(&trade.client_order_id) {
                    self.fills.insert(trade.native_trade_id.clone());
                    self.open_orders.remove(&trade.client_order_id);
                    report.installed_fills.push(trade.native_trade_id.clone());
                } else {
                    report
                        .unattributable_trades
                        .push(trade.native_trade_id.clone());
                }
            }
            for client in &observed.open_client_order_ids {
                if !self.open_orders.contains(client) {
                    report.unknown_open_orders.push(client.clone());
                }
            }
            report.can_send = !self.stopped
                && report.unresolved_fills.is_empty()
                && report.unknown_open_orders.is_empty()
                && report.unattributable_trades.is_empty();
            Ok(report)
        }
    }

    fn write_tape(path: &Path, trades: &[(&str, &str)]) {
        let mut log = DurableLog::open(path).expect("venue tape");
        for (client_order_id, native_trade_id) in trades {
            let payload = Json::object()
                .set("client_order_id", Json::str(*client_order_id))
                .set("venue_order_id", Json::str("simo-recovery"))
                .set("native_trade_id", Json::str(*native_trade_id))
                .set("side", Json::str("BUY"))
                .set("qty", Json::str("1"))
                .set("price", Json::str("100"))
                .set("fee", Json::str("0.01"))
                .set("at_ns", Json::int(1));
            log.append(&payload, true).expect("tape append");
        }
    }

    fn reconciliation_config(pg_port: u16, tape: Option<PathBuf>, boot_file: PathBuf) -> RecoveryConfig {
        RecoveryConfig {
            pg: PgConfig {
                host: "127.0.0.1".into(),
                port: pg_port,
                user: "myrmeon_c".into(),
                password: "myrmeon_c_test_pw".into(),
                database: "myrmeon_c_test".into(),
                application_name: "myrmeon-c-recovery-test".into(),
                connect_timeout_ms: 500,
            },
            stream_id: format!("domain:{DOMAIN}"),
            replay_through_epoch: None,
            venue_tape: tape,
            timeline: "tl-recovery-test".into(),
            boot_file,
            max_events: 10_000,
        }
    }

    // ---- real Economic Core fixture (same opening state as the live kernel) -----

    struct CoreFixture {
        core: EconomicCore,
        strategy: StrategyId,
        timeline: TimelineId,
        logical: LogicalTime,
        mono: MonoTime,
    }

    fn core_fixture() -> CoreFixture {
        core_fixture_for(Mode::Paper, "sim")
    }

    fn core_fixture_for(mode: Mode, venue: &str) -> CoreFixture {
        core_fixture_for_domain(mode, venue, "risk-sim")
    }

    fn core_fixture_for_domain(mode: Mode, venue: &str, risk_domain: &str) -> CoreFixture {
        let timeline = TimelineId::new("tl-core-recovery").unwrap();
        let descriptor = myrmeon_core::core::descriptor_for(
            "dom-sim",
            risk_domain,
            mode,
            venue,
            "acct-sim",
            "BTCUSDT",
            Product::Spot,
            &["BTC", "USDT"],
        )
        .unwrap();
        let config = myrmeon_core::core::EconomicCoreConfig {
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
        core.allocate(
            &strategy,
            &AssetId::new("USDT").unwrap(),
            Cash::parse("6000").unwrap(),
        )
        .unwrap();
        core.allocate_inventory(
            &strategy,
            &AssetId::new("BTC").unwrap(),
            Cash::parse("1").unwrap(),
            Cash::parse("100").unwrap(),
        )
        .unwrap();
        CoreFixture {
            core,
            strategy,
            timeline,
            logical: LogicalTime::new(TimelineId::new("tl-core-recovery").unwrap(), 1000),
            mono: MonoTime::new("boot-test", 1000),
        }
    }

    fn core_proposal(
        fixture: &CoreFixture,
        slot: u32,
        side: Side,
        price: &str,
        qty: &str,
    ) -> myrmeon_core::event::DecisionProposal {
        let descriptor = &fixture.core.config().descriptor;
        let scope = format!("{}-BTCUSDT", descriptor.venue);
        let trigger = TriggerKey {
            mode: descriptor.mode,
            logical_run: LogicalRunId::new("run-1").unwrap(),
            scope: ScopeId::new(&scope).unwrap(),
            schedule_digest: Digest::of(b"schedule"),
            channel: myrmeon_core::ids::ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: fixture.strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = myrmeon_core::core::cut_ref(&scope, slot as u64 + 1, &fixture.timeline)
            .unwrap();
        myrmeon_core::core::proposal_for(
            decision_key,
            trigger,
            cut,
            fixture.strategy.clone(),
            LogicalRunId::new("run-1").unwrap(),
            1,
            0,
            vec![Action::PlaceIoc {
                venue: descriptor.venue.clone(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        )
    }

    fn core_fill_report(
        fixture: &CoreFixture,
        order_ref: &myrmeon_core::event::ApprovedOrderRef,
        native_trade_id: &str,
        kind: myrmeon_core::event::VenueReportKind,
        qty: &str,
        price: &str,
        fee: &str,
    ) -> myrmeon_core::event::VenueReport {
        myrmeon_core::event::VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: AccountId::new("acct-sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: format!("v-{native_trade_id}"),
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
    fn quote_buy_recovery_completes_without_rebooking_last_fill() {
        use myrmeon_core::event::{TransportFact, TransportKind};
        use myrmeon_core::ids::SendAttemptId;
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let price = Price::parse("100").unwrap();
        let mut proposal = core_proposal(&f, 0, Side::Buy, "100", "1");
        proposal.actions = vec![Action::PlaceNative {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot, side: Side::Buy, price, qty: Qty::ZERO,
            total_pusd: None, reduce_only: false,
            native_order: myrmeon_core::native_order::NativeOrder {
                order_type: "MARKET".into(),
                quote_order_qty: Some(Cash::parse("101.12345678").unwrap()),
                ..Default::default()
            },
        }];
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(price)).unwrap();
        let order = &receipt.order_refs[0];
        let id = order.logical_order_id;
        let start = TransportFact {
            writer_id: "gw1".into(), writer_sequence: 1,
            attempt_id: SendAttemptId::derive(id, 1, 0), logical_order_id: id,
            kind: TransportKind::WriterStarted, wire_digest: Digest::of(b"wire"),
            clock: f.mono.clone(), causal_ref: None,
        };
        f.core.install_transport_fact(&start, &f.logical, &f.mono).unwrap();
        let mut restored = EconomicCore::from_state_json(&opening).unwrap();
        let mut events = f.core.drain_events();
        restored.replay_events(&events).unwrap();
        let mut fill = core_fill_report(&f, order, "99", VenueReportKind::Filled, "2.02", "50", "0.101");
        fill.venue = order.venue.clone();
        fill.gross_quote = Some(Cash::parse("101").unwrap());
        let page = ObservedVenueState {
            open_client_order_ids: vec![],
            trades: vec![VenueTrade {
                claim_position: None,
                gross_quote: fill.gross_quote, instrument: Some(fill.instrument.clone()),
                fee_asset: Some(fill.fee_asset.clone()), venue_order_id: fill.venue_order_id.clone(),
                client_order_id: fill.client_order_id.clone(), native_trade_id: "99".into(),
                side: Side::Buy, qty: fill.qty, price: fill.price, fee: fill.fee,
                at_ns: fill.time.ticks_ns,
            }],
        };
        restored.reconcile(&page, &f.logical, &f.mono).unwrap();
        let witness = VenueTerminalWitness { cumulative_qty: fill.qty, product: Product::Spot, report: fill };
        let partial = restored.to_state_json();
        for mismatch in 0..8 {
            let mut bad = witness.clone();
            match mismatch {
                0 => bad.cumulative_qty = Qty::parse("2").unwrap(),
                1 => bad.report.venue_order_id = "another".into(),
                2 => bad.report.native_trade_id = Some("100".into()),
                3 => bad.report.gross_quote = None,
                4 => bad.report.gross_quote = Some(Cash::parse("100").unwrap()),
                5 => bad.report.fee = Cash::ZERO,
                6 => bad.report.price = Price::parse("51").unwrap(),
                _ => bad.report.fee_asset = AssetId::new("BTC").unwrap(),
            }
            assert!(restored.reconcile_terminal(&bad, &f.logical, &f.mono).is_err());
            assert_eq!(restored.to_state_json(), partial);
        }
        restored.reconcile_terminal(&witness, &f.logical, &f.mono).unwrap();
        let completed = restored.to_state_json();
        restored.reconcile_terminal(&witness, &f.logical, &f.mono).unwrap();
        assert_eq!(restored.to_state_json(), completed);
        let settled = restored.order(&id).unwrap();
        assert_eq!(settled.state, myrmeon_core::oms::OrderState::Filled);
        assert_eq!(settled.spent_principal, Cash::parse("101").unwrap());
        assert_eq!(settled.fees, Cash::parse("0.101").unwrap());
        assert_eq!(settled.fills.len(), 1);
        assert!(settled.reserved_cash.is_zero());
        events.extend(restored.drain_events());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), restored.to_state_json());
    }

    /// Build a live core session that produces a durable event set: order A is fully
    /// filled and journaled; order B is installed but its fill was never made durable
    /// before the simulated crash. Returns `(live digest, live state, captured events,
    /// A client id, B client id)`.
    fn live_core_session() -> (Digest, Json, Vec<DomainEvent>, String, String) {
        let mut live = core_fixture();
        // A: decision + install + fill + terminal.
        let proposal_a = core_proposal(&live, 0, Side::Buy, "100", "2");
        let receipt_a = live
            .core
            .admit(
                &proposal_a,
                &live.logical,
                &live.mono,
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        let order_a = receipt_a.order_refs[0].clone();
        let client_a = order_a.client_order_id.as_str().to_string();
        let fill_a = core_fill_report(
            &live,
            &order_a,
            "simt-a",
            VenueReportKind::Filled,
            "2",
            "100",
            "0.2",
        );
        live.core
            .apply_report(&fill_a, &live.logical, &live.mono)
            .unwrap();
        // B: decision + install, no durable fill before the crash.
        let proposal_b = core_proposal(&live, 1, Side::Buy, "100", "1");
        let receipt_b = live
            .core
            .admit(
                &proposal_b,
                &live.logical,
                &live.mono,
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        let client_b = receipt_b.order_refs[0].client_order_id.as_str().to_string();
        let events = live.core.drain_events();
        let live_digest = live.core.semantic_digest();
        (live_digest, live.core.to_state_json(), events, client_a, client_b)
    }

    /// R02 live session spanning two runtime epochs of ONE logical economic stream:
    /// - epoch 1 durably ends at absolute sequence 4 (A decision+install+fill+terminal),
    /// - the service is restarted (recovery replays epoch 1 into a fresh core) and the
    ///   runtime generation 2 continues at absolute sequence 5 (B decision+install).
    ///
    /// Returns `(live digest, live state, events 1..=6, epoch-one event count, A client
    /// id, B client id)`. B is still open, so the venue tape can observe a fill the
    /// journal never made durable.
    fn live_core_two_epoch_session() -> (Digest, Json, Vec<DomainEvent>, usize, String, String) {
        let mut live = core_fixture();
        let proposal_a = core_proposal(&live, 0, Side::Buy, "100", "2");
        let receipt_a = live
            .core
            .admit(
                &proposal_a,
                &live.logical,
                &live.mono,
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        let order_a = receipt_a.order_refs[0].clone();
        let client_a = order_a.client_order_id.as_str().to_string();
        let fill_a = core_fill_report(
            &live,
            &order_a,
            "simt-a",
            VenueReportKind::Filled,
            "2",
            "100",
            "0.2",
        );
        live.core
            .apply_report(&fill_a, &live.logical, &live.mono)
            .unwrap();
        let epoch_one_events = live.core.drain_events();
        assert_eq!(epoch_one_events.len(), 4, "epoch 1 durable prefix is 4");
        // Simulated restart: fresh opening state + recovery replay of epoch 1.
        let mut restarted = core_fixture();
        let epoch_one_digest = epoch_one_events.last().unwrap().event_id;
        let recover = vec![DurableEpoch {
            epoch: 1,
            durable_prefix: 4,
            durable_digest: epoch_one_digest,
            events: epoch_one_events.clone(),
        }];
        let replay = replay_durable_epochs(&recover, &mut restarted.core).unwrap();
        assert_eq!(replay.last_sequence, 4);
        // Runtime generation 2 continues the same absolute stream at sequence 5.
        restarted.core.set_stream_epoch(2);
        let proposal_b = core_proposal(&restarted, 1, Side::Buy, "100", "1");
        let receipt_b = restarted
            .core
            .admit(
                &proposal_b,
                &restarted.logical,
                &restarted.mono,
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        let client_b = receipt_b.order_refs[0].client_order_id.as_str().to_string();
        let epoch_two_events = restarted.core.drain_events();
        assert_eq!(epoch_two_events.len(), 2, "epoch 2 continues at 5..=6");
        for event in &epoch_two_events {
            assert_eq!(event.stream_epoch, 2);
        }
        assert_eq!(epoch_two_events[0].sequence, 5);
        assert_eq!(epoch_two_events[1].sequence, 6);
        let mut events = epoch_one_events;
        events.extend(epoch_two_events);
        let live_digest = restarted.core.semantic_digest();
        (
            live_digest,
            restarted.core.to_state_json(),
            events,
            4,
            client_a,
            client_b,
        )
    }

    fn two_epoch_captured(events: Vec<DomainEvent>, epoch_one_len: usize) -> Vec<DurableEpoch> {
        let (epoch_one, epoch_two) = events.split_at(epoch_one_len);
        let epoch_one = epoch_one.to_vec();
        let epoch_two = epoch_two.to_vec();
        let one_digest = epoch_one.last().unwrap().event_id;
        let one_prefix = epoch_one.last().unwrap().sequence;
        let two_digest = epoch_two.last().unwrap().event_id;
        let two_prefix = epoch_two.last().unwrap().sequence;
        vec![
            DurableEpoch {
                epoch: 1,
                durable_prefix: one_prefix,
                durable_digest: one_digest,
                events: epoch_one,
            },
            DurableEpoch {
                epoch: 2,
                durable_prefix: two_prefix,
                durable_digest: two_digest,
                events: epoch_two,
            },
        ]
    }

    fn tape_payload(
        client_order_id: &str,
        native_trade_id: &str,
        qty: &str,
        price: &str,
        fee: &str,
    ) -> Json {
        Json::object()
            .set("client_order_id", Json::str(client_order_id))
            .set("venue_order_id", Json::str(format!("v-{native_trade_id}")))
            .set("native_trade_id", Json::str(native_trade_id))
            .set("side", Json::str("BUY"))
            .set("qty", Json::str(qty))
            .set("price", Json::str(price))
            .set("fee", Json::str(fee))
            .set("at_ns", Json::int(1))
    }

    // ---- tests ----------------------------------------------------------------

    #[test]
    fn replay_of_captured_event_set_reproduces_pre_crash_semantic_digest() {
        let epochs = captured_prefix();
        // "Live" run: the same captured events were applied before the crash.
        let mut live = MockKernel::default();
        for epoch in &epochs {
            for event in &epoch.events {
                live.replay_event(event).unwrap();
            }
        }
        let pre_crash_digest = live.digest();
        // Recovery: verify + replay the captured durable prefix from scratch.
        let mut recovered = MockKernel::default();
        let outcome = replay_durable_epochs(&epochs, &mut recovered).unwrap();
        assert_eq!(outcome.events, 4);
        assert_eq!(outcome.skipped_events, 0);
        assert_eq!(outcome.last_sequence, 4);
        assert_eq!(outcome.replayed_epochs, vec![1]);
        assert_eq!(outcome.last_event_id, epochs[0].durable_digest);
        assert_eq!(outcome.semantic_digest, pre_crash_digest);
        assert_eq!(recovered.digest(), pre_crash_digest);
        assert_eq!(recovered.fills.len(), 1);
        assert!(recovered.open_orders.is_empty());
    }

    #[test]
    fn duplicate_events_are_idempotent() {
        let epochs = captured_prefix();
        let mut kernel = MockKernel::default();
        let first = replay_durable_epochs(&epochs, &mut kernel).unwrap();
        let state_after_first = kernel.digest();
        let calls_after_first = kernel.replay_calls;
        let second = replay_durable_epochs(&epochs, &mut kernel).unwrap();
        assert_eq!(second.semantic_digest, first.semantic_digest);
        assert_eq!(kernel.digest(), state_after_first);
        assert_eq!(kernel.applied.len(), 4);
        // The kernel is already on the durable prefix, so the identical prefix is skipped
        // rather than re-offered: duplicates never double-apply.
        assert_eq!(second.events, 0);
        assert_eq!(second.skipped_events, 4);
        assert_eq!(second.last_sequence, 4);
        assert_eq!(kernel.replay_calls, calls_after_first);
    }

    #[test]
    fn non_contiguous_durable_prefix_fails_closed() {
        let mut kernel = MockKernel::default();
        // Absolute sequence 1 is missing: a gap must never be treated as a valid prefix.
        let events = vec![order_installed(2, 1, "ns-1", 1)];
        let durable_digest = events.last().unwrap().event_id;
        let epochs = vec![DurableEpoch {
            epoch: 1,
            durable_prefix: 2,
            durable_digest,
            events,
        }];
        let error = replay_durable_epochs(&epochs, &mut kernel).unwrap_err();
        assert!(error.to_string().contains("contiguous"), "{error}");
    }

    #[test]
    fn epoch_that_restarts_sequence_fails_closed() {
        let mut kernel = MockKernel::default();
        let epoch_one = open_order_prefix(1);
        // A legacy un-restored restart reset the absolute sequence to 1; that is a conflict,
        // not a new stream.
        let restarted = order_installed(1, 2, "ns-open-2", 8);
        let restarted_digest = restarted.event_id;
        let epoch_two = DurableEpoch {
            epoch: 2,
            durable_prefix: 1,
            durable_digest: restarted_digest,
            events: vec![restarted],
        };
        let error = replay_durable_epochs(&[epoch_one, epoch_two], &mut kernel).unwrap_err();
        assert!(error.to_string().contains("contiguous"), "{error}");
    }

    #[test]
    fn absolute_epoch_sequences_replay_across_epochs() {
        // R02: epoch 1 durably ends at 3, epoch 2 continues 4..6 as ONE absolute stream.
        let epochs = two_epoch_prefix();
        let mut live = MockKernel::default();
        for epoch in &epochs {
            for event in &epoch.events {
                live.replay_event(event).unwrap();
            }
        }
        let live_digest = live.digest();
        let mut kernel = MockKernel::default();
        let outcome = replay_durable_epochs(&epochs, &mut kernel).unwrap();
        assert_eq!(outcome.replayed_epochs, vec![1, 2]);
        assert_eq!(outcome.events, 6);
        assert_eq!(outcome.skipped_events, 0);
        assert_eq!(outcome.last_sequence, 6);
        assert_eq!(outcome.last_event_id, epochs[1].durable_digest);
        assert_eq!(outcome.semantic_digest, live_digest);
        assert_eq!(kernel.digest(), live_digest);
    }

    #[test]
    fn third_epoch_continues_absolute_sequence() {
        let epochs = three_epoch_prefix();
        let mut kernel = MockKernel::default();
        let outcome = replay_durable_epochs(&epochs, &mut kernel).unwrap();
        assert_eq!(outcome.replayed_epochs, vec![1, 2, 3]);
        assert_eq!(outcome.events, 8);
        assert_eq!(outcome.last_sequence, 8);
        assert_eq!(outcome.last_event_id, epochs[2].durable_digest);
        assert!(kernel.stopped, "replayed STOP_EFFECTIVE applied");
    }

    #[test]
    fn replay_skips_events_already_applied() {
        // A snapshot/partial restore may already be at absolute sequence 3: only 4..6 are
        // replayed, and the result equals a kernel that replayed the whole 1..6 prefix.
        let epochs = two_epoch_prefix();
        let mut kernel = MockKernel::default();
        for event in &epochs[0].events {
            kernel.replay_event(event).unwrap();
        }
        let calls_before = kernel.replay_calls;
        let outcome = replay_durable_epochs(&epochs, &mut kernel).unwrap();
        assert_eq!(outcome.events, 3);
        assert_eq!(outcome.skipped_events, 3);
        assert_eq!(outcome.last_sequence, 6);
        assert_eq!(kernel.replay_calls, calls_before + 3);
        let mut live = MockKernel::default();
        for epoch in &epochs {
            for event in &epoch.events {
                live.replay_event(event).unwrap();
            }
        }
        assert_eq!(outcome.semantic_digest, live.digest());
    }

    #[test]
    fn kernel_ahead_of_durable_prefix_fails_closed() {
        let epochs = two_epoch_prefix();
        let mut kernel = MockKernel::default();
        for epoch in &epochs {
            for event in &epoch.events {
                kernel.replay_event(event).unwrap();
            }
        }
        let extra = issue_event(
            7,
            3,
            DomainEventType::StopEffective,
            Json::object().set("reason", Json::str("local")),
            None,
        );
        kernel.replay_event(&extra).unwrap();
        let error = replay_durable_epochs(&epochs, &mut kernel).unwrap_err();
        assert!(
            error.to_string().contains("ahead") || error.to_string().contains("boundary"),
            "{error}"
        );
    }

    #[test]
    fn pg_unavailable_keeps_durable_prefix_unchanged() {
        let mut kernel = MockKernel::default();
        let before = kernel.digest();
        let dir = temp_dir("pg-unavailable");
        // Port 1 has no PostgreSQL listener: the connect must fail before any event is
        // offered to the kernel and without writing anything.
        let config = reconciliation_config(1, None, dir.join("boot"));
        let error = restore(&config, &mut kernel).unwrap_err();
        assert!(error.to_string().contains("pg connect"), "{error}");
        assert_eq!(kernel.replay_calls, 0);
        assert_eq!(kernel.digest(), before);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fresh_start_needs_no_restore() {
        let mut kernel = MockKernel::default();
        let dir = temp_dir("fresh");
        let config = reconciliation_config(1, None, dir.join("boot"));
        let outcome = restore_economic_state(&config, &mut kernel, 1).unwrap();
        assert!(outcome.restore_complete);
        assert_eq!(outcome.reason, "FRESH_START_NO_RESTORE_REQUIRED");
        assert_eq!(kernel.replay_calls, 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn venue_tape_installs_missing_native_fill_and_completes() {
        let dir = temp_dir("tape-install");
        let tape = dir.join("venue-tape.jsonl");
        write_tape(&tape, &[("ns-open", "simt-recovery-1")]);
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        assert_eq!(kernel.open_client_order_ids(), vec!["ns-open".to_string()]);
        let outcome =
            reconcile_venue_tape(&mut kernel, &tape, &test_timeline(), "boot-test", 1_000, 0)
                .unwrap();
        assert!(outcome.attempted);
        assert_eq!(outcome.tape_records, 1);
        assert_eq!(outcome.installed_fills, vec!["simt-recovery-1".to_string()]);
        assert!(outcome.unresolved_fills.is_empty());
        assert!(outcome.unknown_open_orders.is_empty());
        assert!(outcome.unattributable_trades.is_empty());
        assert!(outcome.complete);
        assert!(kernel.open_client_order_ids().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unattributable_trade_blocks_restore_gate() {
        let dir = temp_dir("tape-unattributable");
        let tape = dir.join("venue-tape.jsonl");
        // No replayed order knows this client id: the trade is a real external fact that
        // cannot be attributed, so completion must stay false.
        write_tape(&tape, &[("ghost-client-1", "simt-ghost")]);
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        let outcome =
            reconcile_venue_tape(&mut kernel, &tape, &test_timeline(), "boot-test", 1_000, 0)
                .unwrap();
        assert_eq!(
            outcome.unattributable_trades,
            vec!["simt-ghost".to_string()]
        );
        assert!(!outcome.complete);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn open_order_without_venue_fact_blocks_restore_gate() {
        let dir = temp_dir("tape-open-unknown");
        let tape = dir.join("venue-tape.jsonl");
        write_tape(&tape, &[]);
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        let outcome =
            reconcile_venue_tape(&mut kernel, &tape, &test_timeline(), "boot-test", 1_000, 0)
                .unwrap();
        assert_eq!(
            outcome.unknown_open_orders,
            vec!["ns-open".to_string()]
        );
        assert!(!outcome.complete);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn paper_terminal_invalid_companion_quarantines_even_a_readable_trade_batch() {
        let dir = temp_dir("terminal-batch");
        let tape = dir.join("venue-tape.jsonl");
        write_tape(&tape, &[("ns-open", "simt-1")]);
        let config = reconciliation_config(0, Some(tape.clone()), dir.join("boot"));
        let load = || load_reconciliation_inputs(&config, RecoveryAccount::TradeTapeOnly, false);
        // A legacy tape on its own retains its historical interpretation.
        let plain = load();
        assert!(plain.differences.is_empty());
        assert_eq!(plain.observed_trades.unwrap().len(), 1);
        let companion = dir.join("venue-tape.jsonl.market-journal");
        let mut journal = DurableLog::open(&companion).unwrap();
        journal.append(&Json::object().set("kind", Json::str("TERMINAL")), true).unwrap();
        drop(journal);
        let blocked = load();
        assert!(blocked.observed_trades.is_none());
        assert!(blocked.terminals.is_empty());
        assert_eq!(blocked.differences, blocked.liability_differences);
        assert_eq!(blocked.differences.len(), 1);
        assert!(blocked.differences[0].starts_with("TERMINAL_WITNESS:"));
        let mut kernel = MockKernel::default();
        assert!(reconcile_venue_tape(&mut kernel, &tape, &test_timeline(), "boot-test", 1000, 0).is_err());
        assert!(kernel.fills.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_venue_tape_is_not_an_empty_observation() {
        let dir = temp_dir("tape-missing");
        let error = read_venue_tape(&dir.join("does-not-exist.jsonl")).unwrap_err();
        assert!(error.to_string().contains("venue trade tape"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tape_digest_chain_is_verified() {
        let dir = temp_dir("tape-tamper");
        let tape = dir.join("venue-tape.jsonl");
        write_tape(&tape, &[("ns-open", "simt-1")]);
        let text = std::fs::read_to_string(&tape).unwrap();
        std::fs::write(&tape, text.replace("\"BUY\"", "\"SELL\"")).unwrap();
        assert!(read_venue_tape(&tape).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- real Economic Core replay tests ---------------------------------------

    fn captured_core_epochs(events: Vec<DomainEvent>) -> Vec<DurableEpoch> {
        let durable_digest = events.last().unwrap().event_id;
        vec![DurableEpoch {
            epoch: 1,
            durable_prefix: events.len() as u64,
            durable_digest,
            events,
        }]
    }

    #[test]
    fn economic_core_replay_reproduces_live_semantic_digest() {
        let (pre_crash_digest, pre_crash_state, events, _, _) = live_core_session();
        let captured_len = events.len();
        // The Trading Service installs its static opening state (balances/allocations/
        // inventory) before recovery; replay then applies the durable prefix on top.
        let mut recovered = core_fixture();
        let epochs = captured_core_epochs(events);
        let outcome = replay_durable_epochs(&epochs, &mut recovered.core).unwrap();
        assert_eq!(outcome.events, captured_len);
        assert_eq!(outcome.last_sequence, captured_len as u64);
        assert_eq!(outcome.semantic_digest, pre_crash_digest);
        assert_eq!(recovered.core.semantic_digest(), pre_crash_digest);
        // The full canonical core state is identical, not only its semantic digest.
        assert_eq!(recovered.core.to_state_json(), pre_crash_state);
        // Duplicate replay of the identical captured set is idempotent in the real kernel.
        let again = replay_durable_epochs(&epochs, &mut recovered.core).unwrap();
        assert_eq!(again.semantic_digest, pre_crash_digest);
        assert_eq!(recovered.core.semantic_digest(), pre_crash_digest);
        assert_eq!(
            recovered.core.last_event_id(),
            Some(epochs[0].durable_digest)
        );
    }

    #[test]
    fn economic_core_two_epoch_replay_reproduces_live_semantic_digest() {
        // R02: one absolute economic stream across two runtime generations; epoch 1 is
        // durable through sequence 4 and epoch 2 continues at 5..=6.
        let (live_digest, live_state, events, epoch_one_len, _, _) =
            live_core_two_epoch_session();
        assert_eq!(events.len(), 6);
        let epochs = two_epoch_captured(events, epoch_one_len);
        assert_eq!(epochs[0].durable_prefix, 4);
        assert_eq!(epochs[1].durable_prefix, 6);
        let mut recovered = core_fixture();
        let outcome = replay_durable_epochs(&epochs, &mut recovered.core).unwrap();
        assert_eq!(outcome.replayed_epochs, vec![1, 2]);
        assert_eq!(outcome.events, 6);
        assert_eq!(outcome.skipped_events, 0);
        assert_eq!(outcome.last_sequence, 6);
        assert_eq!(outcome.last_event_id, epochs[1].durable_digest);
        assert_eq!(outcome.semantic_digest, live_digest);
        assert_eq!(recovered.core.semantic_digest(), live_digest);
        assert_eq!(recovered.core.to_state_json(), live_state);
        // A partial restore that already replayed epoch 1 skips it and replays only 5..=6
        // to the same final state.
        let mut partial = core_fixture();
        let first = replay_durable_epochs(&epochs[..1], &mut partial.core).unwrap();
        assert_eq!(first.last_sequence, 4);
        let resumed = replay_durable_epochs(&epochs, &mut partial.core).unwrap();
        assert_eq!(resumed.skipped_events, 4);
        assert_eq!(resumed.events, 2);
        assert_eq!(resumed.semantic_digest, live_digest);
    }

    #[test]
    fn economic_core_venue_tape_installs_missing_fill_and_keeps_gate_closed_on_unknowns() {
        let (live_digest, _, events, _, client_b) = live_core_session();
        let epochs = captured_core_epochs(events);
        let timeline = TimelineId::new("tl-core-recovery").unwrap();
        // 1. Pure replay reproduces the pre-crash state: order B still open.
        let mut recovered = core_fixture();
        let replay = replay_durable_epochs(&epochs, &mut recovered.core).unwrap();
        assert_eq!(replay.semantic_digest, live_digest);
        assert!(!recovered.core.open_client_order_ids().is_empty());
        // 2. The independent tape observes order B's fill, which was never journaled.
        let dir = temp_dir("core-tape-install");
        let tape = dir.join("venue-tape.jsonl");
        {
            let mut log = DurableLog::open(&tape).unwrap();
            log.append(&tape_payload(&client_b, "simt-b", "1", "100", "0.1"), true)
                .unwrap();
        }
        let outcome = reconcile_venue_tape(
            &mut recovered.core,
            &tape,
            &timeline,
            "boot-test",
            2_000,
            0,
        )
        .unwrap();
        assert_eq!(outcome.installed_fills, vec!["simt-b".to_string()]);
        assert!(outcome.unknown_open_orders.is_empty(), "{outcome:?}");
        assert!(outcome.unresolved_fills.is_empty(), "{outcome:?}");
        assert!(outcome.complete);
        assert!(recovered.core.open_client_order_ids().is_empty());
        assert_ne!(recovered.core.semantic_digest(), live_digest);
        // 3. A second observation that would overfill the same order stays unresolved and
        //    keeps the restore gate closed.
        let dir2 = temp_dir("core-tape-overfill");
        let tape2 = dir2.join("venue-tape.jsonl");
        {
            let mut log = DurableLog::open(&tape2).unwrap();
            log.append(&tape_payload(&client_b, "simt-b", "1", "100", "0.1"), true)
                .unwrap();
            log.append(
                &tape_payload(&client_b, "simt-overflow", "1", "100", "0.1"),
                true,
            )
            .unwrap();
        }
        let mut recovered2 = core_fixture();
        replay_durable_epochs(&epochs, &mut recovered2.core).unwrap();
        let outcome2 = reconcile_venue_tape(
            &mut recovered2.core,
            &tape2,
            &timeline,
            "boot-test",
            2_000,
            0,
        )
        .unwrap();
        assert_eq!(outcome2.installed_fills, vec!["simt-b".to_string()]);
        assert_eq!(
            outcome2.unresolved_fills,
            vec!["simt-overflow".to_string()]
        );
        assert!(!outcome2.complete, "overfill must keep the gate closed");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&dir2).ok();
    }

    // ---- live PostgreSQL test (enabled by MYRMEON_TEST_PG_PORT) --------------------

    fn live_pg_config() -> Option<PgConfig> {
        let port = std::env::var("MYRMEON_TEST_PG_PORT").ok()?.parse::<u16>().ok()?;
        Some(PgConfig {
            host: std::env::var("MYRMEON_TEST_PG_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port,
            user: std::env::var("MYRMEON_TEST_PG_USER").unwrap_or_else(|_| "myrmeon_c".into()),
            password: std::env::var("MYRMEON_TEST_PG_PASSWORD")
                .unwrap_or_else(|_| "myrmeon_c_test_pw".into()),
            database: std::env::var("MYRMEON_TEST_PG_DATABASE")
                .unwrap_or_else(|_| "myrmeon_c_test".into()),
            application_name: "myrmeon-c-recovery-live-test".into(),
            connect_timeout_ms: 5_000,
        })
    }

    #[test]
    fn account_format_refuses_old_or_orphan_checkpoints_without_writing() {
        let dir = temp_dir("checkpoint-versions");
        let status = dir.join("status.json");
        for (suffix, schema) in [
            ("economic-checkpoint.json", "myrmeon-economic-checkpoint/1"),
            ("economic-checkpoint.current.json", "myrmeon-economic-checkpoint-pointer/1"),
            ("economic-checkpoint.0.json", "myrmeon-economic-checkpoint/2"),
            ("economic-checkpoint.1.json", "myrmeon-economic-checkpoint/2"),
        ] {
            let path = status.with_extension(suffix);
            let row = Json::object().set("schema", Json::str(schema)).canonical_bytes();
            std::fs::write(&path, &row).unwrap();
            for epoch in [0, 4] {
                let error = crate::economic_checkpoint::preflight(&status, epoch).unwrap_err();
                assert!(error.to_string().contains("REINITIALIZE_REQUIRED"));
                assert_eq!(std::fs::read(&path).unwrap(), row);
            }
            std::fs::remove_file(path).unwrap();
        }
        let path = status.with_extension("economic-checkpoint.json");
        let row = Json::object().set("schema", Json::str(ECONOMIC_CHECKPOINT_SCHEMA)).canonical_bytes();
        std::fs::write(&path, &row).unwrap();
        assert!(crate::economic_checkpoint::preflight(&status, 0).is_err());
        let error = read_economic_checkpoint(&path, "domain:synthetic", Digest::ZERO).err().unwrap();
        assert!(!error.to_string().contains("REINITIALIZE_REQUIRED"));
        assert_eq!(std::fs::read(&path).unwrap(), row);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn account_format_every_prefix_matches_full_and_compact_replay() {
        let (expected_digest, expected, events, _, _) = live_core_session();
        let mut prefix = core_fixture().core;
        for index in 0..=events.len() {
            for image in [prefix.recovery_image().unwrap(), prefix.compact_recovery_image().unwrap()] {
                let mut restored = EconomicCore::from_recovery_image(image).unwrap();
                restored.replay_events(&events[index..]).unwrap();
                assert_eq!(restored.semantic_digest(), expected_digest, "cut {index}");
                assert_eq!(restored.to_state_json(), expected, "cut {index}");
            }
            if let Some(event) = events.get(index) {
                prefix.replay_event(event).unwrap();
            }
        }
    }

    #[test]
    fn round9_final_economic_checkpoint_file_scope_seal_and_readback() {
        let dir = temp_dir("economic-checkpoint");
        let path = dir.join("checkpoint.json");
        let opening = Digest::of(b"opening");
        let anchor = RecoveryAnchor { epoch: 1, sequence: 123, event_id: Digest::of(b"anchor") };
        let image = Json::object().set("test", Json::str("sealed image payload"));
        assert!(read_economic_checkpoint(&path, "domain:test", opening).unwrap().is_none());
        save_economic_checkpoint(&path, "domain:test", opening, EconomicCheckpoint {
            anchor, prior_horizon: 99, witnessed_account: true, image: image.clone(),
        }).unwrap();
        let restored = read_economic_checkpoint(&path, "domain:test", opening).unwrap().unwrap();
        assert_eq!(restored.anchor, anchor);
        assert_eq!(restored.prior_horizon, 99);
        assert!(restored.witnessed_account);
        assert_eq!(restored.image, image);
        assert!(read_economic_checkpoint(&path, "domain:other", opening).is_err());
        assert!(read_economic_checkpoint(&path, "domain:test", Digest::ZERO).is_err());
        let changed = Json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap()
            .set("prior_horizon", Json::int(100));
        std::fs::write(&path, changed.canonical_bytes()).unwrap();
        assert!(read_economic_checkpoint(&path, "domain:test", opening).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Read across the real PG page boundary, then verify a hole in page two fails closed.
    /// These are well-formed event envelopes for the loader, not a synthetic economic ledger.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn consolidated_pg_recovery_pages_validate_boundary() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        crate::journal::ensure_schema(&mut pg).expect("journal schema");
        let stream = format!("round8-page-test-{}-{}", std::process::id(), crate::jsonutil::now_ns());
        let quoted = pg::quote_literal(&stream);
        let events: Vec<_> = (1..=1025).map(|sequence| issue_event(sequence, 1,
            DomainEventType::DecisionAccepted, Json::object(), None)).collect();
        for page in events.chunks(64) {
            let values: Vec<_> = page.iter().map(|event| format!(
                "({}, {}, {}, {}, {}, {}::jsonb, {}, {}, {})",
                quoted, event.stream_epoch, event.sequence,
                pg::quote_literal(&event.event_id.hex()), pg::quote_literal(event.event_type.as_str()),
                pg::quote_literal(&event.to_json().canonical_string()),
                pg::quote_literal(event.logical_run.as_str()), event.auth_generation, event.financial_revision
            )).collect();
            pg.simple_query(&format!("INSERT INTO myrmeon_journal.journal_events (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision) VALUES {};", values.join(","))).expect("insert isolated events");
        }
        pg.simple_query(&format!("INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({}, 1, 1025, {});", quoted, pg::quote_literal(&events.last().unwrap().event_id.hex()))).expect("insert watermark");
        let loaded = load_durable_epochs(&mut pg, &stream, None, 2000).expect("paged load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].events.len(), 1025);
        assert!(loaded[0].events.iter().zip(&events).all(|(a,b)| a.event_id == b.event_id));
        let anchor = RecoveryAnchor { epoch: 1, sequence: 1024, event_id: events[1023].event_id };
        let tail = load_durable_epochs_after(&mut pg, &stream, None, 1, Some(anchor)).expect("one-event anchored tail");
        assert_eq!(tail[0].events, vec![events[1024].clone()]);
        let wrong = RecoveryAnchor { event_id: Digest::of(b"wrong anchor"), ..anchor };
        assert!(load_durable_epochs_after(&mut pg, &stream, None, 1, Some(wrong)).is_err());
        let head = RecoveryAnchor { sequence: 1025, event_id: events[1024].event_id, ..anchor };
        assert!(load_durable_epochs_after(&mut pg, &stream, None, 1, Some(head)).unwrap()[0].events.is_empty());
        // The first event is current. A legacy tail after a good checkpoint
        // must fail both paths, without replacing that row or the watermark.
        pg.simple_query(&format!("BEGIN; UPDATE myrmeon_journal.journal_events
            SET payload = jsonb_set(payload, '{{schema}}', to_jsonb('myrmeon-domain-event/1'::text))
            WHERE stream_id = {quoted} AND sequence = 1025")).unwrap();
        for base in [None, Some(anchor)] {
            let error = load_durable_epochs_after(&mut pg, &stream, None, 2000, base).unwrap_err();
            assert!(error.to_string().contains("REINITIALIZE_REQUIRED"), "{error}");
        }
        let rows = pg.simple_query(&format!("SELECT payload->>'schema' FROM myrmeon_journal.journal_events
            WHERE stream_id = {quoted} AND sequence = 1025")).unwrap();
        assert_eq!(row_text(&rows[0], 0, "schema").unwrap(), "myrmeon-domain-event/1");
        pg.simple_query("ROLLBACK").unwrap();
        pg.simple_query(&format!("DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {} AND sequence = 1025;", quoted)).expect("remove last row");
        assert!(load_durable_epochs_after(&mut pg, &stream, None, 1, Some(anchor)).is_err());
        let error = load_durable_epochs(&mut pg, &stream, None, 2000).expect_err("second-page gap must fail closed");
        assert!(error.to_string().contains("durable prefix gap"));
        pg.simple_query(&format!("DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};", quoted, quoted)).expect("clean isolated test rows");
        eprintln!("LIVE_PG consolidated_pg_recovery_pages_validate_boundary: 1025 rows verified; missing page-two row rejected");
    }

    /// End-to-end durable replay against a real PostgreSQL (R02): writes a real Economic
    /// Core event set spanning TWO runtime epochs as journal-shaped ABSOLUTE per-epoch
    /// watermarks (epoch 1 prefix 4, epoch 2 prefix 6), reads them back through the
    /// recovery read path, replays 1..=6 into a freshly constructed core, reconciles a real
    /// venue tape that carries a fill the journal never made durable, and checks the
    /// restore gate plus the absolute-prefix gap/regression fail-closed paths.
    /// Requires `MYRMEON_TEST_PG_PORT` and a dedicated disposable database.
    #[test]
    fn live_pg_durable_replay_and_reconciliation() {
        let Some(pg_config) = live_pg_config() else {
            eprintln!("SKIP live_pg_durable_replay_and_reconciliation: MYRMEON_TEST_PG_PORT not set");
            return;
        };
        let mut pg = PgConnection::connect(&pg_config).expect("live pg connect");
        eprintln!("LIVE_PG recovery::live_pg_durable_replay_and_reconciliation starting");
        crate::journal::ensure_schema(&mut pg).expect("journal schema");
        // The core fixture risk domain is "risk-sim"; the Journal stream identity must
        // match the events' domain (recovery verifies the domain/stream binding).
        let stream_id = "domain:risk-sim".to_string();
        // Leftovers from an earlier failed run of this disposable test.
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&stream_id),
            pg::quote_literal(&stream_id)
        ))
        .expect("pre-clean live recovery rows");
        let (live_digest, live_state, events, epoch_one_len, client_a, client_b) =
            live_core_two_epoch_session();
        assert_eq!(events.len(), 6, "R02 stream: epoch1 1..=4, epoch2 5..=6");
        let epoch_one_events = &events[..epoch_one_len];
        let epoch_two_events = &events[epoch_one_len..];
        let epoch_one_digest = epoch_one_events.last().unwrap().event_id;
        let epoch_one_prefix = epoch_one_events.last().unwrap().sequence;
        let epoch_two_digest = epoch_two_events.last().unwrap().event_id;
        let epoch_two_prefix = epoch_two_events.last().unwrap().sequence;
        assert_eq!((epoch_one_prefix, epoch_two_prefix), (4, 6));
        for event in &events {
            let payload = event.to_json().canonical_string();
            pg.simple_query(&format!(
                "INSERT INTO myrmeon_journal.journal_events (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision) \
                 VALUES ({}, {}, {}, {}, {}, {}::jsonb, {}, {}, {}) ON CONFLICT DO NOTHING;",
                pg::quote_literal(&stream_id),
                event.stream_epoch,
                event.sequence,
                pg::quote_literal(&event.event_id.hex()),
                pg::quote_literal(event.event_type.as_str()),
                pg::quote_literal(&payload),
                pg::quote_literal(event.logical_run.as_str()),
                event.auth_generation,
                event.financial_revision
            ))
            .expect("insert journalled event");
        }
        // R02: per-(stream, epoch) watermark rows hold the ABSOLUTE durable prefix, so the
        // second runtime generation records 6, not a per-epoch 2.
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) \
             VALUES ({}, 1, {}, {}), ({}, 2, {}, {}) \
             ON CONFLICT (stream_id, epoch) DO UPDATE SET durable_prefix = EXCLUDED.durable_prefix, durable_digest = EXCLUDED.durable_digest;",
            pg::quote_literal(&stream_id),
            epoch_one_prefix,
            pg::quote_literal(&epoch_one_digest.hex()),
            pg::quote_literal(&stream_id),
            epoch_two_prefix,
            pg::quote_literal(&epoch_two_digest.hex())
        ))
        .expect("insert absolute epoch watermarks");
        let watermarks = pg
            .simple_query(&format!(
                "SELECT epoch, durable_prefix FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY epoch;",
                pg::quote_literal(&stream_id)
            ))
            .expect("read back watermarks");
        assert_eq!(watermarks.len(), 2);
        assert_eq!(watermarks[0][1].as_deref(), Some("4"));
        assert_eq!(watermarks[1][1].as_deref(), Some("6"));
        let max_prefix = pg
            .simple_query(&format!(
                "SELECT COALESCE(MAX(durable_prefix), 0) FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
                pg::quote_literal(&stream_id)
            ))
            .expect("max absolute prefix");
        assert_eq!(max_prefix[0][0].as_deref(), Some("6"));

        let dir = temp_dir("live-pg");
        let tape = dir.join("venue-tape.jsonl");
        {
            // The durable prefix already knows A's fill; the tape repeats it (must be
            // skipped) and adds B's real fill, which was lost with the crash.
            let mut log = DurableLog::open(&tape).unwrap();
            log.append(&tape_payload(&client_a, "simt-a", "2", "100", "0.2"), true)
                .unwrap();
            log.append(&tape_payload(&client_b, "simt-b", "1", "100", "0.1"), true)
                .unwrap();
        }
        let config = RecoveryConfig {
            pg: pg_config,
            stream_id: stream_id.clone(),
            replay_through_epoch: Some(2),
            venue_tape: Some(tape),
            timeline: "tl-core-recovery".into(),
            boot_file: dir.join("boot"),
            max_events: 10_000,
        };
        let mut recovered = core_fixture();
        let outcome = restore(&config, &mut recovered.core).expect("live restore");
        assert_eq!(outcome.replay.events, 6);
        assert_eq!(outcome.replay.skipped_events, 0);
        assert_eq!(outcome.durable_prefix, 6);
        assert_eq!(outcome.durable_digest, epoch_two_digest);
        assert_eq!(outcome.replay.replayed_epochs, vec![1, 2]);
        // Deterministic absolute replay reproduces the two-epoch live state exactly (before
        // the venue tape is consulted).
        assert_eq!(outcome.replay.semantic_digest, live_digest);
        assert!(outcome.reconciliation.attempted);
        assert!(outcome.reconciliation.complete, "{:?}", outcome.reconciliation);
        assert!(outcome.restore_complete, "{}", outcome.reason);
        assert_eq!(
            outcome.reconciliation.installed_fills,
            vec!["simt-b".to_string()]
        );
        // Both orders are now terminal: A from the durable fill, B from the tape.
        assert!(recovered.core.open_client_order_ids().is_empty());
        assert_ne!(outcome.replay.semantic_digest, recovered.core.semantic_digest());
        // Re-running against the same durable prefix produces the same outcome.
        let mut again = core_fixture();
        let second = restore(&config, &mut again.core).expect("live restore again");
        assert_eq!(
            second.replay.semantic_digest,
            outcome.replay.semantic_digest
        );
        assert_eq!(
            second.reconciliation.installed_fills,
            outcome.reconciliation.installed_fills
        );
        assert!(second.restore_complete);

        // R02 fail-closed loader checks (read-only; bogus rows are removed immediately).
        // 1) An epoch claiming absolute prefix 8 without durable sequences 7..=8 is a gap.
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({}, 99, 8, {}) ON CONFLICT (stream_id, epoch) DO NOTHING;",
            pg::quote_literal(&stream_id),
            pg::quote_literal(&"11".repeat(32))
        ))
        .expect("insert gap epoch");
        let gap_error = load_durable_epochs(&mut pg, &stream_id, None, 10_000)
            .expect_err("absolute prefix gap must fail closed");
        assert!(gap_error.to_string().contains("gap"), "{gap_error}");
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {} AND epoch = 99;",
            pg::quote_literal(&stream_id)
        ))
        .expect("remove gap epoch");
        // 2) A later epoch claiming a smaller absolute prefix is a regression.
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({}, 98, 5, {}) ON CONFLICT (stream_id, epoch) DO NOTHING;",
            pg::quote_literal(&stream_id),
            pg::quote_literal(&"22".repeat(32))
        ))
        .expect("insert regressed epoch");
        let regression_error = load_durable_epochs(&mut pg, &stream_id, None, 10_000)
            .expect_err("absolute prefix regression must fail closed");
        assert!(
            regression_error.to_string().contains("regress"),
            "{regression_error}"
        );
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {} AND epoch = 98;",
            pg::quote_literal(&stream_id)
        ))
        .expect("remove regressed epoch");
        // 3) `replay_through_epoch` still scopes recovery to prior runtime generations.
        let scoped = load_durable_epochs(&mut pg, &stream_id, Some(1), 10_000)
            .expect("scoped durable epochs");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].epoch, 1);
        assert_eq!(scoped[0].durable_prefix, 4);

        // Cleanup this disposable test stream.
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&stream_id),
            pg::quote_literal(&stream_id)
        ))
        .expect("cleanup live recovery rows");
        std::fs::remove_dir_all(&dir).ok();
        // The live test proves the durable state equals the pre-crash state and that the
        // full snapshot round-trip is exact for the recovered core.
        assert_eq!(
            EconomicCore::from_state_json(&live_state)
                .expect("snapshot round trip")
                .semantic_digest(),
            live_digest
        );
    }
    /// R9 T06 / 06b additive restore gate: valid coverage is bound to the verified durable
    /// journal head; missing/corrupt/stale/version-mismatched index coverage fails closed
    /// with stable reason codes (never a false "not executed").
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_identity_restore_gate_fails_closed_without_valid_coverage() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        crate::journal::ensure_schema(&mut pg).expect("journal schema");
        let _ = pg.simple_query(crate::journal::IDENTITY_INDEX_DOWN_SQL);
        crate::journal::ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = crate::journal::IdentityIndexConfig {
            enabled: true,
            required_version: crate::journal::IDENTITY_INDEX_VERSION,
        };
        let stream = format!(
            "round9-identity-recovery-{}-{}",
            std::process::id(),
            crate::jsonutil::now_ns()
        );
        let events: Vec<DomainEvent> = (1..=2)
            .map(|sequence| {
                issue_event(
                    sequence,
                    1,
                    DomainEventType::DecisionAccepted,
                    Json::object()
                        .set("decision_key", Json::str(format!("{:064x}", sequence)))
                        .set(
                            "payload_digest",
                            Json::str(Digest::of(format!("recovery-{sequence}").as_bytes()).hex()),
                        ),
                    None,
                )
            })
            .collect();
        let values: Vec<String> = events
            .iter()
            .map(|event| {
                format!(
                    "({}, {}, {}, {}, {}, {}::jsonb, {}, {}, {})",
                    pg::quote_literal(&stream),
                    event.stream_epoch,
                    event.sequence,
                    pg::quote_literal(&event.event_id.hex()),
                    pg::quote_literal(event.event_type.as_str()),
                    pg::quote_literal(&event.to_json().canonical_string()),
                    pg::quote_literal(event.logical_run.as_str()),
                    event.auth_generation,
                    event.financial_revision
                )
            })
            .collect();
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_events (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision) VALUES {};",
            values.join(",")
        ))
        .expect("journal rows");
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({}, 1, 2, {});",
            pg::quote_literal(&stream),
            pg::quote_literal(&events[1].event_id.hex())
        ))
        .expect("journal watermark");
        let state = crate::journal::rebuild_identity_index(&mut pg, &identity, &stream)
            .expect("identity backfill");
        assert_eq!(state.coverage_sequence, 2);
        let recovery = RecoveryConfig {
            pg: config.clone(),
            stream_id: stream.clone(),
            replay_through_epoch: None,
            venue_tape: None,
            timeline: "tl-identity-recovery-test".into(),
            boot_file: std::env::temp_dir().join("round9-identity-recovery.boot"),
            max_events: 100,
        };
        let proof = verify_identity_index_for_restore(
            &recovery,
            crate::journal::IDENTITY_INDEX_VERSION,
        )
        .expect("valid coverage proof");
        assert_eq!(proof.schema, crate::journal::IDENTITY_INDEX_SCHEMA);
        assert_eq!(proof.stream_id, stream);
        assert_eq!(proof.coverage_sequence, 2);
        assert_eq!(proof.journal_head_sequence, 2);
        assert_eq!(proof.journal_head_event_id, events[1].event_id);
        assert_eq!(proof.coverage_event_id, events[1].event_id);
        assert_eq!(proof.generation, state.generation);
        let fail = |label: &str, needle: &str| {
            let error = verify_identity_index_for_restore(
                &recovery,
                crate::journal::IDENTITY_INDEX_VERSION,
            )
            .expect_err(label);
            let text = error.to_string();
            assert!(text.contains(needle), "{label}: expected {needle}, got {text}");
        };
        // Missing coverage row.
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("delete coverage");
        fail("missing", "IDENTITY_INDEX_MISSING");
        // Corrupt coverage: stale sequence, wrong anchor, wrong version.
        crate::journal::rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild");
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_meta SET coverage_sequence = 1 WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("stale sequence");
        fail("stale sequence", "IDENTITY_INDEX_COVERAGE_MISMATCH");
        crate::journal::rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild 2");
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_meta SET coverage_event_id = repeat('0',64) WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("wrong anchor");
        fail("wrong anchor", "IDENTITY_INDEX_COVERAGE_MISMATCH");
        crate::journal::rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild 3");
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_meta SET index_version = 2 WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("wrong version");
        fail("wrong version", "IDENTITY_INDEX_VERSION_MISMATCH");
        // Missing index object (the additive schema was rolled back): unavailable, never a
        // negative identity answer.
        let _ = pg.simple_query(crate::journal::IDENTITY_INDEX_DOWN_SQL);
        fail("missing object", "IDENTITY_INDEX_UNAVAILABLE");
        // Cleanup: journal authority rows and any remaining additive objects only.
        let _ = pg.simple_query(crate::journal::IDENTITY_INDEX_DOWN_SQL);
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&stream),
            pg::quote_literal(&stream)
        ))
        .expect("cleanup journal rows");
    }

    // ---- W1 typed per-order evidence and the distinct liability verdict ----

    fn open_observation(client: &str) -> RecoveryOrderObservation {
        RecoveryOrderObservation {
            client_order_id: client.to_string(),
            state: RecoveryOrderState::Open,
            venue_order_id: Some("0x01".into()),
            native_trade_ids: Vec::new(),
            issue: None,
        }
    }

    #[test]
    fn explicit_open_observation_is_propagated_and_not_unknown() {
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        let outcome = reconcile_observed_evidence(
            &mut kernel,
            &[],
            &["ns-open".to_string()],
            &test_timeline(),
            "boot-test",
            2_000,
            0,
        )
        .unwrap();
        assert!(outcome.attempted);
        assert!(outcome.complete);
        assert!(outcome.unknown_open_orders.is_empty());
        assert_eq!(kernel.open_client_order_ids(), vec!["ns-open".to_string()]);
    }

    #[test]
    fn observed_open_survives_terminal_phase_local_coverage() {
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        let observed: BTreeSet<String> = ["ns-open".to_string()].into_iter().collect();
        // This is the exact order used by reconcile_restored: reconcile trades,
        // then (possibly) apply terminals, then add only unobserved local opens.
        let mut outcome = reconcile_observed_raw(
            &mut kernel,
            &[],
            &observed,
            &test_timeline(),
            "boot-test",
            2_000,
            0,
        )
        .unwrap();
        add_unobserved_local_open(&kernel, &observed, &mut outcome);
        assert!(outcome.unknown_open_orders.is_empty(), "{outcome:?}");
        assert!(outcome.complete);
    }

    fn lost_ack_order(f: &mut CoreFixture, slot: u32, instrument: &str, unknown: bool) -> String {
        lost_ack_order_sized(f, slot, instrument, unknown, "1")
    }

    fn lost_ack_order_sized(f: &mut CoreFixture, slot: u32, instrument: &str, unknown: bool, qty: &str) -> String {
        let mut proposal = core_proposal(f, slot, Side::Buy, "100", qty);
        let price = Price::parse("100").unwrap();
        proposal.actions = vec![Action::PlaceNative {
            venue: f.core.config().descriptor.venue.clone(),
            instrument: InstrumentId::new(instrument).unwrap(),
            product: Product::Spot, side: Side::Buy, price, qty: Qty::parse(qty).unwrap(),
            total_pusd: None, reduce_only: false,
            native_order: myrmeon_core::native_order::NativeOrder {
                order_type: "LIMIT".into(), time_in_force: Some("GTC".into()), ..Default::default()
            },
        }];
        hand_off_order(f, slot, &proposal, unknown)
    }

    fn hand_off_order(f: &mut CoreFixture, slot: u32, proposal: &DecisionProposal, unknown: bool) -> String {
        use myrmeon_core::event::{TransportFact, TransportKind};
        use myrmeon_core::ids::SendAttemptId;
        let price = Price::parse("100").unwrap();
        let receipt = f.core.admit(proposal, &f.logical, &f.mono, Some(price)).unwrap();
        let order = receipt.order_refs.first().unwrap_or_else(|| panic!("{:?}", receipt.disposition));
        let id = order.logical_order_id;
        let mut fact = TransportFact {
            writer_id: "gw".into(), writer_sequence: u64::from(slot) * 2 + 1,
            attempt_id: SendAttemptId::derive(id, 1, 0), logical_order_id: id,
            kind: TransportKind::WriterStarted, wire_digest: Digest::of(b"wire"),
            clock: f.mono.clone(), causal_ref: None,
        };
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        fact.writer_sequence += 1;
        fact.kind = if unknown { TransportKind::PossiblySent } else { TransportKind::HandedOff };
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        order.client_order_id.as_str().to_owned()
    }

    fn open_report(rows: &[(&str, &str)]) -> NativeRecoveryReport {
        NativeRecoveryReport {
            orders: rows.iter().map(|(client, native)| RecoveryOrderObservation {
                venue_order_id: Some((*native).into()), ..open_observation(client)
            }).collect(),
            order_coverage_complete: true,
            ..Default::default()
        }
    }

    pub(crate) fn native_outcome(core: &mut EconomicCore, report: NativeRecoveryReport, epoch: u64) -> RecoveryOutcome {
        let mut config = reconciliation_config(1, None, PathBuf::from("unused-open-boot"));
        config.timeline = core.timeline().as_str().to_owned();
        let mut observations = load_reconciliation_inputs(&config, RecoveryAccount::External(None), false);
        apply_native_recovery_report(&mut observations, &report);
        let replay = ReplayOutcome {
            last_sequence: core.seq(), last_event_id: core.last_event_id().unwrap(),
            ..Default::default()
        };
        reconcile_restored(&config, core, &AuthorityClockHandle::new("boot-native-open"),
            epoch, observations, RestoredPrefix {
                replay, prior_horizon: 0, account_horizon: 0, checkpoint_status: "DISABLED".into(), checkpoint_base: 0,
                checkpoint_details: Json::Null, native_report: Some(report), previously_witnessed_account: false,
            }).unwrap()
    }

    fn open_trade(client: &str, native: &str, trade: &str) -> VenueTrade {
        VenueTrade {
            claim_position: None,
            gross_quote: None,
            instrument: Some(InstrumentId::new("BTCUSDT").unwrap()),
            fee_asset: Some(AssetId::new("USDT").unwrap()),
            venue_order_id: native.into(), client_order_id: client.into(), native_trade_id: trade.into(),
            side: Side::Buy, qty: Qty::parse("0.25").unwrap(), price: Price::parse("100").unwrap(),
            fee: Cash::parse("0.025").unwrap(), at_ns: 1200,
        }
    }

    #[test]
    fn shutdown_handoff_needs_original_order_history_before_recovery() {
        check_shutdown_handoff(false);
    }

    #[test]
    fn shutdown_handoff_survives_emergency_escalation_and_checkpoint() {
        check_shutdown_handoff(true);
    }

    fn check_shutdown_handoff(emergency: bool) {
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let client = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        f.core.stop_for_command("lane", "stop", "maintenance-upgrade-restart", &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        let mut restored = f.core.clone();
        let cut = myrmeon_core::core::ShutdownCut {
            scope: ScopeId::new("lane").unwrap(), writer_instance: Digest::of(b"writer"),
            shutdown_command: "drain".into(), stop_command: "stop".into(),
            gateway_facts: 2, venue_reports: 0, monitor_clients: vec![client.clone()],
            durable_prefix: f.core.seq(), durable_digest: f.core.last_event_id().unwrap(),
        };
        f.core.record_shutdown_boundary(&cut, &f.logical, &f.mono).unwrap();
        let close = f.core.drain_events();
        let obligations = close[0].payload.get("obligations").and_then(Json::as_array).unwrap();
        assert_eq!(obligations.len(), 1);
        assert_eq!(obligations[0].str_field("client_order_id"), Ok(client.as_str()));
        assert_eq!(obligations[0].str_field("rescan"), Ok("FROM_ORIGINAL_ORDER_BEFORE_REOPEN"));
        restored.replay_events(&close).unwrap();
        if emergency {
            // The close is durable but the supervisor has not yet committed.
            f.core.stop_for_command("lane", "urgent", "emergency", &f.logical, &f.mono).unwrap();
            restored.replay_events(&f.core.drain_events()).unwrap();
            assert_eq!(restored.shutdown_handoff_clients(), Some(vec![client.clone()]));
            restored = EconomicCore::from_recovery_image(restored.compact_recovery_image().unwrap()).unwrap();
            assert_eq!(restored.active_stop_command_id(), Some("urgent"));
            assert_eq!(restored.stop_command("stop").unwrap().1, "maintenance-upgrade-restart");
        }
        assert_eq!(restored.shutdown_handoff_clients(), Some(vec![client.clone()]));
        let before = restored.order_by_client_id(&client).unwrap().clone();
        let fill = open_trade(&client, "101", "11");
        assert!(reconcile_observed_trades(&mut restored, std::slice::from_ref(&fill),
            &f.timeline, "raw", 2000, 0).is_err());
        let mut raw = NativeRecoveryReport::default();
        raw.evidence.trades.push(fill.clone());
        let denied = native_outcome(&mut restored, raw, 2);
        assert_eq!(denied.reason, "SHUTDOWN_HANDOFF_RESCAN_REQUIRED");
        assert!(!denied.restore_complete && !denied.liability_recovered());
        assert_eq!(restored.order_by_client_id(&client), Some(&before));
        assert!(restored.drain_events().is_empty() && restored.is_stopped());
        let mut scan = open_report(&[(&client, "101")]);
        scan.orders[0].native_trade_ids.push("11".into());
        scan.evidence.trades.push(fill);
        let recovered = native_outcome(&mut restored, scan.clone(), 3);
        assert!(recovered.liability_recovered(), "{:?}", recovered.diagnostics);
        let posted = restored.order_by_client_id(&client).unwrap().clone();
        assert!(posted.reserved_cash.is_positive() && posted.reserved_cash < before.reserved_cash);
        assert_eq!(posted.fills.len(), 1);
        restored.drain_events();
        assert!(native_outcome(&mut restored, scan.clone(), 4).liability_recovered());
        assert!(restored.is_stopped() && restored.drain_events().is_empty());
        assert_eq!(restored.order_by_client_id(&client), Some(&posted));
        assert_eq!(restored.shutdown_handoff_clients(), Some(vec![client.clone()]));

        // Only confirmed terminal coverage of the remaining hold retires this
        // obligation. No scan or settlement clears either kind of STOP.
        scan.orders[0].state = RecoveryOrderState::Terminal;
        let qty = Qty::parse("0.25").unwrap();
        scan.evidence.terminals.push(VenueTerminalWitness {
            product: Product::Spot, cumulative_qty: qty,
            report: VenueReport {
                claim_position: None, venue: VenueId::new("binance").unwrap(),
                account: AccountId::new("acct-sim").unwrap(), instrument: InstrumentId::new("BTCUSDT").unwrap(),
                client_order_id: client.clone(), venue_order_id: "101".into(), native_trade_id: None,
                kind: VenueReportKind::Canceled, qty, price: Price::ZERO, fee: Cash::ZERO,
                fee_asset: AssetId::new("USDT").unwrap(), gross_quote: None,
                time: LogicalTime::new(f.timeline.clone(), 1500), provenance: "synthetic".into(),
            },
        });
        let closed = native_outcome(&mut restored, scan, 5);
        assert!(closed.liability_recovered(), "{:?}", closed.diagnostics);
        assert_eq!(restored.order_by_client_id(&client).unwrap().state, myrmeon_core::oms::OrderState::Canceled);
        assert!(restored.is_stopped() && restored.shutdown_handoff_clients().is_none());
        if !emergency {
            // The previous close cannot turn a new order into an inherited one.
            restored.end_personal_maintenance(&f.logical, &f.mono, None).unwrap();
            f.core = restored;
            let later = lost_ack_order(&mut f, 1, "BTCUSDT", true);
            f.core.stop_for_command("lane", "later-stop", "emergency", &f.logical, &f.mono).unwrap();
            assert_eq!(f.core.recovery_obligation_client_order_ids(), vec![later]);
            assert!(f.core.shutdown_handoff_clients().is_none());
        }
    }

    #[test]
    fn native_open_repairs_lost_sent_and_unknown_once_and_replays_the_exact_hold() {
        use myrmeon_core::oms::OrderState;
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let mut replay = f.core.clone();
        let sent = lost_ack_order(&mut f, 0, "BTCUSDT", false);
        let unknown = lost_ack_order(&mut f, 1, "BTCUSDT", true);
        let rows = [(sent.as_str(), "101"), (unknown.as_str(), "102")];
        assert_eq!(f.core.order_by_client_id(&sent).unwrap().state, OrderState::Sent);
        assert_eq!(f.core.order_by_client_id(&unknown).unwrap().state, OrderState::Unknown);
        replay.replay_events(&f.core.drain_events()).unwrap();
        let outcome = native_outcome(&mut f.core, open_report(&rows), 2);
        assert!(outcome.liability_recovered(), "{:?}", outcome.diagnostics);
        assert!(!outcome.restore_complete && !outcome.diagnostics.bool_field("narrow_personal_recovery_eligible").unwrap());
        for (client, native) in rows {
            let mut expected = replay.order_by_client_id(client).unwrap().clone();
            expected.state = OrderState::Acked;
            expected.venue_order_id = Some(native.into());
            assert_eq!(f.core.order_by_client_id(client), Some(&expected));
        }
        let events = f.core.drain_events();
        assert_eq!(events.len(), 2);
        for event in &events {
            assert_eq!(event.event_type, DomainEventType::OrderAcknowledged);
            assert_eq!(event.stream_epoch, 2);
            let ack = VenueReport::from_json(event.payload.get("report").unwrap()).unwrap();
            assert_eq!(ack.kind, VenueReportKind::Accepted);
            assert!(ack.qty.is_zero() && ack.price.is_zero() && ack.fee.is_zero());
            assert!(ack.gross_quote.is_none() && ack.native_trade_id.is_none());
        }
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.semantic_snapshot(), f.core.semantic_snapshot());
        assert!(native_outcome(&mut replay, open_report(&rows), 3).liability_recovered());
        assert!(replay.drain_events().is_empty());
        let mut rebound = open_report(&rows);
        rebound.orders[0].venue_order_id = Some("999".into());
        assert!(!native_outcome(&mut replay, rebound, 4).liability_recovered());
        assert_eq!(replay.order_by_client_id(&sent).unwrap().venue_order_id.as_deref(), Some("101"));
        assert!(replay.drain_events().is_empty());
    }

    #[test]
    fn native_open_isolates_unverified_and_disputed_siblings_before_mutation() {
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let suspect = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        let sibling = lost_ack_order(&mut f, 1, "BTCUSDT", false);
        f.core.drain_events();
        for case in 0..16 {
            let mut core = f.core.clone();
            let mut report = open_report(&[(&suspect, "51"), (&sibling, "52")]);
            let mut trade = open_trade(&suspect, "51", "11");
            report.orders[0].native_trade_ids.push("11".into());
            match case {
                0 => report.orders[0].venue_order_id = None,
                1 => report.orders[0].venue_order_id = Some(String::new()),
                2 => report.orders[0].venue_order_id = Some("051".into()),
                3 => report.orders[0].issue = Some("unverified".into()),
                4 => report.orders[0].state = RecoveryOrderState::Unknown,
                5 => report.orders.push(report.orders[0].clone()),
                6 => report.orders[0].client_order_id = "not-ours".into(),
                7 => trade.instrument = Some(InstrumentId::new("ETHUSDT").unwrap()),
                8 => trade.side = Side::Sell,
                9 => trade.venue_order_id = "777".into(),
                10 => trade.native_trade_id = "12".into(),
                11 => trade.qty = Qty::parse("1").unwrap(),
                12 => report.evidence.trades.push(trade.clone()),
                15 => trade.gross_quote = Some(Cash::parse("25").unwrap()),
                13 | 14 => {
                    let row = VenueReport {
                        claim_position: None,
                        venue: VenueId::new("binance").unwrap(), account: AccountId::new("acct-sim").unwrap(),
                        instrument: InstrumentId::new("BTCUSDT").unwrap(), client_order_id: suspect.clone(),
                        venue_order_id: "51".into(), native_trade_id: None, kind: VenueReportKind::Canceled,
                        qty: Qty::ZERO, price: Price::ZERO, fee: Cash::ZERO, fee_asset: AssetId::new("USDT").unwrap(),
                        gross_quote: None, time: f.logical.clone(), provenance: "synthetic".into(),
                    };
                    if case == 13 {
                        report.evidence.terminals.push(VenueTerminalWitness {
                            report: row, product: Product::Spot, cumulative_qty: Qty::ZERO,
                        });
                    } else {
                        report.evidence.close_activations.push(row);
                    }
                }
                _ => unreachable!(),
            }
            report.evidence.trades.push(trade);
            let result = native_outcome(&mut core, report, 2);
            assert!(!result.restore_complete && !result.liability_recovered(), "case {case}");
            assert_eq!(core.order_by_client_id(&suspect), f.core.order_by_client_id(&suspect), "case {case}");
            assert_eq!(core.order_by_client_id(&sibling).unwrap().venue_order_id.as_deref(), Some("52"), "case {case}");
            let events = core.drain_events();
            assert_eq!(events.len(), 1, "case {case}");
            assert_eq!(events[0].event_type, DomainEventType::OrderAcknowledged);
        }
    }

    #[test]
    fn native_open_cannot_take_a_pending_execution_before_it_posts() {
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let first = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        let second = lost_ack_order(&mut f, 1, "BTCUSDT", false);
        let held = VenueReport {
            claim_position: None, gross_quote: None,
            venue: VenueId::new("binance").unwrap(), account: AccountId::new("acct-sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(), client_order_id: first.clone(),
            venue_order_id: "51".into(), native_trade_id: Some("11".into()),
            kind: VenueReportKind::PartiallyFilled, qty: Qty::parse("0.25").unwrap(),
            price: Price::parse("100").unwrap(), fee: Cash::parse("0.025").unwrap(),
            fee_asset: AssetId::new("BNB").unwrap(), time: f.logical.clone(), provenance: "synthetic".into(),
        };
        // This quote-only account cannot post a charge in a third asset.
        assert!(f.core.apply_report(&held, &f.logical, &f.mono).is_err());
        assert_eq!(f.core.pending_fill_count(), 1);
        let events = f.core.drain_events();
        assert!(events.iter().any(|event| event.payload.str_field("disposition") == Ok("FILL_PENDING")));
        let image = f.core.recovery_image().unwrap();
        for (order, trade, collision) in [("52", "11", true), ("51", "12", true), ("52", "12", false)] {
            let mut core = EconomicCore::from_recovery_image(image.clone()).unwrap();
            let mut report = open_report(&[(&first, "51"), (&second, order)]);
            report.orders[0].state = RecoveryOrderState::Unknown;
            report.orders[0].venue_order_id = None;
            report.orders[1].native_trade_ids.push(trade.into());
            report.evidence.trades.push(open_trade(&second, order, trade));
            let expected = BTreeSet::from([first.clone(), second.clone()]);
            let mut batch = RecoveryOpenOrders { report: &report, expected: &expected, refused: BTreeMap::new() };
            batch.install(&mut core, &f.logical, &f.mono);
            assert_eq!(batch.refused.contains_key(&second), collision, "{order}/{trade}");
            assert_eq!(batch.refused.contains_key(&first), collision, "{order}/{trade}");
            assert_eq!(core.pending_fill_count(), 1);
            assert_eq!(core.order_by_client_id(&first), f.core.order_by_client_id(&first));
            if collision {
                assert_eq!(core.order_by_client_id(&second), f.core.order_by_client_id(&second));
                assert!(core.drain_events().is_empty());
            }
        }
    }

    #[test]
    fn native_open_and_terminal_only_collisions_quarantine_every_claimant() {
        for state in [RecoveryOrderState::Open, RecoveryOrderState::Terminal] {
            let mut f = core_fixture_for(Mode::LiveControlled, "binance");
            let first = lost_ack_order(&mut f, 0, "BTCUSDT", true);
            let second = lost_ack_order(&mut f, 1, "BTCUSDT", false);
            f.core.drain_events();
            let mut report = open_report(&[(&first, "51"), (&second, "51")]);
            for row in &mut report.orders {
                row.state = state;
                if state == RecoveryOrderState::Terminal {
                    report.evidence.terminals.push(VenueTerminalWitness {
                        report: VenueReport {
                            claim_position: None,
                            venue: VenueId::new("binance").unwrap(), account: AccountId::new("acct-sim").unwrap(),
                            instrument: InstrumentId::new("BTCUSDT").unwrap(), client_order_id: row.client_order_id.clone(),
                            venue_order_id: "51".into(), native_trade_id: None, kind: VenueReportKind::Canceled,
                            qty: Qty::ZERO, price: Price::ZERO, fee: Cash::ZERO, fee_asset: AssetId::new("USDT").unwrap(),
                            gross_quote: None, time: f.logical.clone(), provenance: "synthetic".into(),
                        },
                        product: Product::Spot, cumulative_qty: Qty::ZERO,
                    });
                }
            }
            let outcome = native_outcome(&mut f.core, report, 2);
            assert!(!outcome.restore_complete && !outcome.liability_recovered());
            assert_eq!(outcome.monitor_quarantine().unwrap(), BTreeSet::from([first, second]));
            assert!(f.core.drain_events().is_empty());
        }
    }

    #[test]
    fn native_open_does_not_duplicate_a_missing_sibling_issue() {
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let missing = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        let sibling = lost_ack_order(&mut f, 1, "BTCUSDT", false);
        f.core.drain_events();
        let mut report = open_report(&[(&missing, "51"), (&sibling, "52")]);
        report.orders[0].state = RecoveryOrderState::Unknown;
        report.orders[0].issue = Some("unavailable".into());
        let result = native_outcome(&mut f.core, report, 2);
        assert!(!result.restore_complete && !result.liability_recovered());
        let details = result.diagnostics.get("liability_recovery").unwrap();
        assert_eq!(details.get("issues").unwrap().as_array().unwrap().len(), 1);
        assert!(f.core.order_by_client_id(&missing).unwrap().venue_order_id.is_none());
        assert_eq!(f.core.order_by_client_id(&sibling).unwrap().venue_order_id.as_deref(), Some("52"));
    }

    #[test]
    fn native_open_scopes_collisions_to_the_registered_instrument() {
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        f.core.install_spot_instrument(InstrumentId::new("ETHUSDT").unwrap(), AssetId::new("ETH").unwrap()).unwrap();
        let a = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        let b = lost_ack_order(&mut f, 1, "BTCUSDT", true);
        let c = lost_ack_order(&mut f, 2, "ETHUSDT", true);
        f.core.drain_events();
        let conflict = open_report(&[(&a, "71"), (&b, "71"), (&c, "71")]);
        assert!(!native_outcome(&mut f.core, conflict, 2).liability_recovered());
        for client in [&a, &b] {
            assert!(f.core.order_by_client_id(client).unwrap().venue_order_id.is_none());
        }
        assert_eq!(f.core.order_by_client_id(&c).unwrap().venue_order_id.as_deref(), Some("71"));
        assert_eq!(f.core.drain_events().len(), 1);
        let valid = open_report(&[(&a, "71"), (&b, "72"), (&c, "71")]);
        assert!(native_outcome(&mut f.core, valid, 3).liability_recovered());
        assert_eq!(f.core.drain_events().len(), 2);
    }

    #[test]
    fn native_open_partial_is_booked_from_the_original_trade_once_and_holds_the_remainder() {
        use myrmeon_core::oms::OrderState;
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let id = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        let prior = f.core.order_by_client_id(&id).unwrap().reserved_cash;
        f.core.drain_events();
        let batch = || {
            let mut report = open_report(&[(&id, "101")]);
            report.orders[0].native_trade_ids.push("11".into());
            report.evidence.trades.push(open_trade(&id, "101", "11"));
            report
        };
        let outcome = native_outcome(&mut f.core, batch(), 2);
        assert!(outcome.liability_recovered(), "{:?}", outcome.diagnostics);
        let partial = f.core.order_by_client_id(&id).unwrap().clone();
        assert_eq!(partial.state, OrderState::PartiallyFilled);
        assert_eq!(partial.fills.len(), 1);
        assert_eq!(partial.filled_qty, Cash::parse("0.25").unwrap());
        assert!(partial.reserved_cash.is_positive() && partial.reserved_cash < prior);
        let events = f.core.drain_events();
        assert_eq!(events.iter().filter(|e| e.event_type == DomainEventType::FillApplied).count(), 1);
        assert!(native_outcome(&mut f.core, batch(), 3).liability_recovered());
        assert!(f.core.drain_events().is_empty());
        let mut wrong = batch();
        wrong.evidence.trades[0].fee = Cash::ZERO;
        assert!(!native_outcome(&mut f.core, wrong, 4).liability_recovered());
        assert!(!native_outcome(&mut f.core, open_report(&[(&id, "101")]), 5).liability_recovered());
        assert!(f.core.drain_events().is_empty());
        assert_eq!(f.core.order_by_client_id(&id), Some(&partial));
    }

    #[test]
    fn native_open_recovers_an_unknown_booked_partial_and_replays_legacy_acks() {
        use myrmeon_core::oms::{OrderState, RECOVERED_PARTIAL_OPEN};
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let mut replay = f.core.clone();
        let id = lost_ack_order(&mut f, 0, "BTCUSDT", false);
        replay.replay_events(&f.core.drain_events()).unwrap();
        let batch = || {
            let mut report = open_report(&[(&id, "101")]);
            report.orders[0].native_trade_ids.push("11".into());
            report.evidence.trades.push(open_trade(&id, "101", "11"));
            report
        };
        assert!(native_outcome(&mut f.core, batch(), 2).liability_recovered());
        let partial = f.core.order_by_client_id(&id).unwrap().clone();
        assert_eq!(partial.state, OrderState::PartiallyFilled);
        assert_eq!(partial.filled_qty, Cash::parse("0.25").unwrap());
        assert!(partial.reserved_cash.is_positive());
        let events = f.core.drain_events();
        replay.replay_events(&events).unwrap();

        // A later uncertain observation hides the working state, never the
        // installed fill. The next proof repeats only that original fill.
        let ack = events.iter().find(|e| e.event_type == DomainEventType::OrderAcknowledged).unwrap();
        let mut report = VenueReport::from_json(ack.payload.get("report").unwrap()).unwrap();
        let mut now = ack.logical_time.clone();
        now.ticks_ns += 1;
        report.time = now.clone();
        report.kind = VenueReportKind::Unknown;
        report.provenance = "synthetic-unknown".into();
        f.core.apply_report(&report, &now, &f.mono).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.order_by_client_id(&id).unwrap().state, OrderState::Unknown);
        assert_eq!(replay.semantic_snapshot(), f.core.semantic_snapshot());

        // Previously published ACKs after UNKNOWN must still replay as ACKED.
        // Only new verified evidence may correct that historical state.
        let mut legacy = replay.clone();
        now.ticks_ns += 1;
        report.time = now.clone();
        report.kind = VenueReportKind::Accepted;
        report.provenance = "recovery-native-open".into();
        f.core.apply_report(&report, &now, &f.mono).unwrap();
        let old = f.core.drain_events();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].payload.str_field("state"), Ok("ACKED"));
        legacy.replay_events(&old).unwrap();
        assert_eq!(legacy.order_by_client_id(&id).unwrap().state, OrderState::Acked);
        assert_eq!(legacy.semantic_snapshot(), f.core.semantic_snapshot());

        for mut restored in [replay, legacy] {
            let mut verifier = restored.clone();
            assert!(native_outcome(&mut restored, batch(), 3).liability_recovered());
            assert_eq!(restored.order_by_client_id(&id), Some(&partial));
            let correction = restored.drain_events();
            assert_eq!(correction.len(), 1);
            let event = &correction[0];
            assert_eq!(event.event_type, DomainEventType::OrderAcknowledged);
            assert_eq!(event.payload.str_field("state"), Ok("PARTIALLY_FILLED"));
            assert_eq!(event.payload.get("report").unwrap().str_field("provenance"), Ok(RECOVERED_PARTIAL_OPEN));
            let mut wrong = event.clone();
            wrong.payload = wrong.payload.set("state", Json::str("ACKED"));
            wrong.payload_digest = Digest::of_json(&wrong.payload);
            wrong.event_id = wrong.compute_event_id();
            assert!(verifier.replay_event(&wrong).is_err());
            verifier.replay_events(&correction).unwrap();
            assert_eq!(verifier.semantic_snapshot(), restored.semantic_snapshot());
            assert!(native_outcome(&mut verifier, batch(), 4).liability_recovered());
            assert!(verifier.drain_events().is_empty());
            assert_eq!(verifier.order_by_client_id(&id), Some(&partial));
        }
    }

    fn liability_outcome(orders: Vec<RecoveryOrderObservation>) -> RecoveryOutcome {
        liability_outcome_configured(orders, false, |_| {})
    }

    fn liability_outcome_configured(
        orders: Vec<RecoveryOrderObservation>,
        previously_witnessed_account: bool,
        configure: impl FnOnce(&mut MockKernel),
    ) -> RecoveryOutcome {
        let report = NativeRecoveryReport {
            orders,
            order_coverage_complete: true,
            ..Default::default()
        };
        mock_report_outcome(report, RecoveryAccount::External(None), previously_witnessed_account, configure)
    }

    fn mock_report_outcome(
        report: NativeRecoveryReport,
        account: RecoveryAccount<'_>,
        previously_witnessed_account: bool,
        configure: impl FnOnce(&mut MockKernel),
    ) -> RecoveryOutcome {
        let config = reconciliation_config(1, None, PathBuf::from("unused-liability-boot"));
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        kernel.gtc_only = true;
        configure(&mut kernel);
        let mut observations = load_reconciliation_inputs(&config, account, false);
        if matches!(account, RecoveryAccount::External(None)) {
            assert!(observations.differences.iter()
                .any(|row| row.starts_with("EXTERNAL_ACCOUNT_WITNESS_REQUIRED:")));
        }
        apply_native_recovery_report(&mut observations, &report);
        let replay = ReplayOutcome {
            last_sequence: kernel.current_sequence(),
            last_event_id: kernel.last_event_id().unwrap_or(Digest::ZERO),
            ..Default::default()
        };
        reconcile_restored(
            &config,
            &mut kernel,
            &AuthorityClockHandle::new("boot-liability-test"),
            2,
            observations,
            RestoredPrefix {
                replay,
                prior_horizon: 0, account_horizon: 0,
                checkpoint_status: "DISABLED".into(),
                checkpoint_base: 0,
                checkpoint_details: Json::Null,
                native_report: Some(report),
                previously_witnessed_account,
            },
        )
        .unwrap()
    }

    #[test]
    fn account_witness_floor_tracks_execution_and_original_order_without_aging_on_replay() {
        use DomainEventType::*;
        let row = |kind, payload| account_event_floor(&issue_event(7, 2, kind, payload, None));
        assert_eq!(row(OrderInstalled, Json::object()), 7000);
        assert_eq!(row(TransportInstalled, Json::object()), 7000);
        let time = Json::object().set("timeline", Json::str(test_timeline().as_str()))
            .set("ticks_ns", Json::int(4200));
        let fill = Json::object().set("report", Json::object().set("time", time.clone()));
        assert_eq!(row(FillApplied, fill.clone()), 4200);
        assert_eq!(row(OrderTerminal, fill.clone()), 4200);
        assert_eq!(row(OrderAcknowledged, fill), 4200);
        let alien = time.set("timeline", Json::str("other"));
        assert_eq!(row(FillApplied, Json::object().set("report", Json::object().set("time", alien))), 7000);
        assert_eq!(row(OrderTerminal, Json::Null), 7000);
        let witness = Json::object().set("cutoff_ns", Json::int(5000));
        assert_eq!(row(RecoveryObserved, Json::object().set("witness", witness)
            .set("disposition", Json::str("ACCOUNT_DIFFERENCES"))), 5000);
        assert_eq!(row(RecoveryObserved, Json::object()), 7000);
        let mut receipt = issue_event(7, 2, RecoveryObserved, Json::object()
            .set("source", Json::str("venue-account-trade-tape"))
            .set("observed_logical_ns", Json::int(7000))
            .set("occurrence_ns", Json::int(4200)), Some(LogicalOrderId(Digest::of(b"known-order"))));
        assert_eq!(account_event_floor(&receipt), 7000);
        receipt.fill_ref = Some(Digest::of(b"known-trade"));
        assert_eq!(account_event_floor(&receipt), 4200);
        receipt.payload = receipt.payload.set("observed_logical_ns", Json::int(6999));
        assert_eq!(account_event_floor(&receipt), 7000);
    }

    #[test]
    fn account_witness_pin_formats_never_fall_back_or_override() {
        let dir = temp_dir("account-pin");
        let path = dir.join("witness.json");
        let text = "{\r\n  \"z\": 1, \"a\": 2\r\n}\r\n";
        let raw = "b4062316856a0a30c5bdc6fabf70ba78efc07ffb2fedac9982c61f6344e69c42";
        let expected = Json::parse(text).unwrap();
        let canonical = Digest::of_json(&expected).hex();
        let config = Json::object().set("account_witness", Json::str(path.to_str().unwrap()));
        let raw_config = config.clone()
            .set("account_witness_digest_format", Json::str("RAW_BYTES_V1"))
            .set("account_witness_sha256", Json::str(raw));
        let legacy = config.clone().set("account_witness_sha256", Json::str(&canonical));
        let file = WitnessFile::configured(&raw_config).unwrap().unwrap();
        let old = WitnessFile::configured(&legacy).unwrap().unwrap();
        assert!(!file.reserved_only());
        assert!(file.read().is_err());
        assert!(WitnessFile::configured(&config).unwrap().unwrap().reserved_only());
        std::fs::write(&path, text).unwrap();
        assert_eq!(file.read().unwrap(), expected);
        assert_eq!(old.read().unwrap(), expected);
        let wrong = config.clone().set("account_witness_sha256", Json::str(raw));
        assert!(WitnessFile::configured(&wrong).unwrap().unwrap().read().is_err());
        let wrong = raw_config.clone().set("account_witness_sha256", Json::str(&canonical));
        assert!(WitnessFile::configured(&wrong).unwrap().unwrap().read().is_err());
        let rc = reconciliation_config(1, None, dir.join("unused-boot"));
        let cut = || load_reconciliation_inputs(&rc, RecoveryAccount::External(Some(file)), false);
        let native = || NativeRecoveryEvidence { account: Some(Json::object()), ..Default::default() };
        let mut valid = cut();
        apply_native_recovery_evidence(&mut valid, native());
        assert_eq!(valid.account.as_ref(), Some(&expected));
        assert_eq!(valid.account_source, "EXTERNAL");
        std::fs::write(&path, expected.canonical_bytes()).unwrap();
        assert_eq!(old.read().unwrap(), expected);
        let mut mismatch = cut();
        apply_native_recovery_evidence(&mut mismatch, native());
        assert!(mismatch.account.is_none());
        assert!(mismatch.differences.iter().any(|d| d.contains("witness digest differs")));
        std::fs::write(&path, b"").unwrap();
        assert!(file.read().is_err() && old.read().is_err());
        let mut no_file = load_reconciliation_inputs(&rc, RecoveryAccount::External(None), false);
        apply_native_recovery_evidence(&mut no_file, native());
        assert_eq!(no_file.account_source, "NATIVE_READ_ONLY");
        assert!(no_file.account.is_some());
    }

    #[test]
    fn account_witness_configuration_rejects_orphan_and_malformed_pins() {
        let pin = Json::object().set("account_witness_sha256", Json::str("a".repeat(64)));
        let file = Json::object().set("account_witness", Json::str("history.json"));
        for bad in [
            pin.clone(),
            pin.clone().set("account_witness", Json::str("")),
            pin.clone().set("account_witness", Json::str("  ")),
            pin.clone().set("account_witness", Json::str(" history.json")),
            pin.set("account_witness", Json::Null),
            file.clone().set("account_witness_digest_format", Json::str("RAW_BYTES_V1")),
            file.clone().set("account_witness_digest_format", Json::str("UNKNOWN"))
                .set("account_witness_sha256", Json::str("0".repeat(64))),
            file.clone().set("account_witness_sha256", Json::str("xxx")),
            file.set("account_witness_sha256", Json::str(format!("a{}b", "é".repeat(31)))),
        ] {
            assert!(WitnessFile::configured(&bad).is_err(), "{bad:?}");
        }
        assert!(WitnessFile::configured(&Json::object()).unwrap().is_none());
    }

    #[test]
    fn liability_recovers_without_whole_account_witness_but_strict_path_stays_blocked() {
        let outcome = liability_outcome(vec![open_observation("ns-open")]);
        assert!(!outcome.restore_complete);
        assert_eq!(outcome.reason, "VENUE_RECONCILIATION_INCOMPLETE");
        assert!(outcome.liability_recovered());
        assert!(outcome.narrow_personal_recovery_eligible());
        assert_eq!(outcome.diagnostics.get("liability_recovered").and_then(Json::as_bool), Some(true));
        assert_eq!(outcome.diagnostics.bool_field("pre_apply_gtc_only"), Ok(true));
        assert_eq!(outcome.diagnostics.bool_field("previously_witnessed_account"), Ok(false));
        assert_eq!(outcome.diagnostics.int_field("pending_installations"), Ok(0));
        assert_eq!(outcome.diagnostics.bool_field("pending_prediction_redemptions"), Ok(false));
        assert_eq!(outcome.diagnostics.bool_field("narrow_personal_recovery_eligible"), Ok(true));
        let detail = outcome.diagnostics.get("liability_recovery").unwrap();
        assert_eq!(detail.str_field("schema"), Ok("myrmeon-liability-recovery/1"));
        assert_eq!(detail.str_field("status"), Ok("RECOVERED"));
        assert_eq!(detail.int_field("order_count"), Ok(1));
        assert_eq!(detail.int_field("open_count"), Ok(1));
        assert_eq!(detail.int_field("unknown_count"), Ok(0));
        assert_eq!(detail.int_field("conflict_count"), Ok(0));
        assert!(outcome
            .diagnostics
            .get("witness_differences")
            .and_then(Json::as_array)
            .is_some_and(|rows| rows.iter().any(|row| row
                .as_str()
                .is_some_and(|text| text.starts_with("EXTERNAL_ACCOUNT_WITNESS_REQUIRED:")))));
    }

    #[test]
    fn liability_and_narrow_scope_block_pending_installs_and_redemption_holds() {
        let install = liability_outcome_configured(
            vec![open_observation("ns-open")],
            false,
            |kernel| kernel.pending_installs = 1,
        );
        assert!(!install.liability_recovered());
        assert!(!install.narrow_personal_recovery_eligible());
        assert_eq!(install.diagnostics.int_field("pending_installations"), Ok(1));
        assert_eq!(
            install.diagnostics.bool_field("narrow_personal_recovery_eligible"),
            Ok(false)
        );
        let detail = install.diagnostics.get("liability_recovery").unwrap();
        assert_eq!(detail.int_field("pending_installations"), Ok(1));
        assert_eq!(detail.str_field("status"), Ok("BLOCKED"));

        let redemption = liability_outcome_configured(
            vec![open_observation("ns-open")],
            false,
            |kernel| kernel.pending_redemptions = true,
        );
        assert!(!redemption.liability_recovered());
        assert!(!redemption.narrow_personal_recovery_eligible());
        assert_eq!(
            redemption.diagnostics.bool_field("pending_prediction_redemptions"),
            Ok(true)
        );
        let detail = redemption.diagnostics.get("liability_recovery").unwrap();
        assert_eq!(detail.bool_field("pending_prediction_redemptions"), Ok(true));
        assert_eq!(detail.str_field("status"), Ok("BLOCKED"));
    }

    #[test]
    fn narrow_scope_requires_pre_apply_gtc_and_no_whole_account_history() {
        let non_gtc = liability_outcome_configured(
            vec![open_observation("ns-open")],
            false,
            |kernel| kernel.gtc_only = false,
        );
        // The generic own-liability assessment can still be recovered, but the
        // pre-apply narrow GTC lane must not be selected.
        assert!(non_gtc.liability_recovered());
        assert!(!non_gtc.narrow_personal_recovery_eligible());
        assert_eq!(non_gtc.diagnostics.bool_field("pre_apply_gtc_only"), Ok(false));

        let historical = liability_outcome_configured(
            vec![open_observation("ns-open")],
            true,
            |_| {},
        );
        assert!(historical.liability_recovered());
        assert!(!historical.narrow_personal_recovery_eligible());
        assert_eq!(
            historical.diagnostics.bool_field("previously_witnessed_account"),
            Ok(true)
        );
        assert_eq!(
            historical
                .diagnostics
                .get("liability_recovery")
                .unwrap()
                .bool_field("previously_witnessed_account"),
            Ok(true)
        );
    }

    #[test]
    fn liability_blocks_when_any_local_obligation_is_not_covered() {
        // A report that ran but omitted the one locally open obligation is not
        // coverage. The local open order also remains UNKNOWN to reconciliation.
        let outcome = liability_outcome(Vec::new());
        assert!(!outcome.restore_complete);
        assert!(!outcome.liability_recovered());
        let detail = outcome.diagnostics.get("liability_recovery").unwrap();
        assert_eq!(detail.str_field("status"), Ok("BLOCKED"));
        assert_eq!(detail.bool_field("order_coverage_complete"), Ok(false));
        assert_eq!(detail.int_field("expected_order_count"), Ok(1));
        assert_eq!(detail.int_field("order_count"), Ok(0));
        assert_eq!(detail.int_field("unknown_count"), Ok(0));
        assert_eq!(outcome.reconciliation.unknown_open_orders, vec!["ns-open".to_string()]);
    }

    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    #[test]
    fn unsent_review_never_discards_a_native_conflict_on_an_empty_local_set() {
        let check = |report, prior, pending, redemption| {
            let out = mock_report_outcome(report, RecoveryAccount::External(None), prior, |k| {
                k.open_orders.clear();
                k.pending_installs = pending;
                k.pending_redemptions = redemption;
            });
            assert!(!out.restore_complete);
            out.diagnostics.bool_field("unsent_review_eligible").unwrap()
        };
        assert!(check(open_report(&[]), false, 0, false));
        assert!(!check(open_report(&[]), true, 0, false));
        assert!(!check(open_report(&[]), false, 1, false));
        assert!(!check(open_report(&[]), false, 0, true));
        assert!(!check(NativeRecoveryReport::default(), false, 0, false));
        assert!(!check(open_report(&[("ns-other", "101")]), false, 0, false));
        for issue in ["EXTERNAL_WALLET_ORDER_UNRESOLVED", "WALLET_FILL_INDEX_DISAGREEMENT",
                      "EXTERNAL_WALLET_FILL_UNRESOLVED", "SPOT_HISTORY_IDENTITY_CONFLICT"] {
            let mut report = open_report(&[]);
            report.issues.push(issue.into());
            assert!(!check(report, false, 0, false), "{issue}");
        }
        let mut filled = open_report(&[]);
        filled.evidence.trades.push(open_trade("ns-other", "101", "trade"));
        assert!(!check(filled, false, 0, false));
        let mut account = open_report(&[]);
        account.evidence.account = Some(Json::object());
        assert!(!check(account, false, 0, false));
    }

    #[test]
    fn unsent_review_preserves_initial_export_selection() {
        let dir = temp_dir("unsent-review");
        let tape = dir.join("history");
        let companion = dir.join("history.market-journal");
        let config = reconciliation_config(1, Some(tape.clone()), dir.join("boot"));
        let observed = || load_reconciliation_inputs(&config, RecoveryAccount::External(None), false);
        assert!(observed().venue_exports_absent);
        for (i, path) in [companion, tape].into_iter().enumerate() {
            std::fs::write(&path, b"invalid").unwrap();
            let original = observed();
            std::fs::rename(&path, dir.join(format!("retained-{i}"))).unwrap();
            assert!(!original.venue_exports_absent);
            assert!(observed().venue_exports_absent);
        }
    }

    #[test]
    fn rc4_cold_history_conflict_alone_blocks_recovery() {
        // Strict completion and narrow personal recovery are mutually exclusive.
        for (account, strict) in [
            (RecoveryAccount::TradeTapeOnly, true),
            (RecoveryAccount::External(None), false),
        ] {
            let mut report = open_report(&[("ns-open", "0x01")]);
            let clean = mock_report_outcome(report.clone(), account, false, |_| {});
            assert_eq!(clean.restore_complete, strict);
            assert!(clean.liability_recovered());
            assert_eq!(clean.narrow_personal_recovery_eligible(), !strict);
            assert_eq!(clean.diagnostics.bool_field("can_recheck_personal"), Ok(!strict));

            report.issues = vec!["SPOT_HISTORY_IDENTITY_CONFLICT".into()];
            let blocked = mock_report_outcome(report, account, false, |_| {});
            assert!(!blocked.restore_complete);
            assert!(!blocked.liability_recovered());
            assert!(!blocked.narrow_personal_recovery_eligible());
            assert_eq!(blocked.diagnostics.bool_field("can_recheck_personal"), Ok(false));
            let detail = blocked.diagnostics.get("liability_recovery").unwrap();
            assert_eq!(detail.get("issues"), Some(&Json::array(vec![
                Json::str("LIABILITY_COLLECTION: SPOT_HISTORY_IDENTITY_CONFLICT"),
            ])));
        }
    }

    #[test]
    fn liability_blocks_unknown_conflict_and_any_observation_issue() {
        for state in [RecoveryOrderState::Unknown, RecoveryOrderState::Conflict] {
            let mut observation = open_observation("ns-open");
            observation.state = state;
            observation.issue = Some("independent observation was not resolved".into());
            let outcome = liability_outcome(vec![observation]);
            assert!(!outcome.liability_recovered(), "{state:?}");
            assert_eq!(outcome.diagnostics.bool_field("can_recheck_personal"),
                Ok(state == RecoveryOrderState::Unknown));
            let detail = outcome.diagnostics.get("liability_recovery").unwrap();
            assert_eq!(detail.str_field("status"), Ok("BLOCKED"));
            assert_eq!(detail.int_field("open_count"), Ok(0));
            assert_eq!(
                detail.int_field("unknown_count"),
                Ok(if state == RecoveryOrderState::Unknown { 1 } else { 0 })
            );
            assert_eq!(
                detail.int_field("conflict_count"),
                Ok(if state == RecoveryOrderState::Conflict { 1 } else { 0 })
            );
            assert!(!detail.get("issues").and_then(Json::as_array).unwrap().is_empty());
        }
        let mut with_issue = open_observation("ns-open");
        with_issue.issue = Some("a warning on an otherwise OPEN order still blocks".into());
        let outcome = liability_outcome(vec![with_issue]);
        assert!(!outcome.liability_recovered());
        // An issue-bearing order is not forwarded as an explicit OPEN id.
        assert_eq!(outcome.reconciliation.unknown_open_orders, vec!["ns-open".to_string()]);
    }

    #[test]
    fn raw_evidence_compatibility_cannot_claim_typed_liability_coverage() {
        let mut kernel = MockKernel::default();
        replay_durable_epochs(&[open_order_prefix(1)], &mut kernel).unwrap();
        let config = reconciliation_config(1, None, PathBuf::from("unused-compat-boot"));
        let mut observations = load_reconciliation_inputs(
            &config,
            RecoveryAccount::External(None),
            false,
        );
        let report = NativeRecoveryReport::from_evidence(NativeRecoveryEvidence::default());
        assert!(!report.order_coverage_complete);
        apply_native_recovery_report(&mut observations, &report);
        let outcome = reconcile_restored(
            &config,
            &mut kernel,
            &AuthorityClockHandle::new("boot-compat-test"),
            2,
            observations,
            RestoredPrefix {
                replay: ReplayOutcome::default(),
                prior_horizon: 0, account_horizon: 0,
                checkpoint_status: "DISABLED".into(),
                checkpoint_base: 0,
                checkpoint_details: Json::Null,
                native_report: Some(report),
                previously_witnessed_account: false,
            },
        )
        .unwrap();
        assert!(!outcome.restore_complete);
        assert!(!outcome.liability_recovered());
        let detail = outcome.diagnostics.get("liability_recovery").unwrap();
        assert_eq!(detail.bool_field("native_collector_ran"), Ok(true));
        assert_eq!(detail.bool_field("order_coverage_complete"), Ok(false));
        assert_eq!(detail.str_field("status"), Ok("BLOCKED"));
    }

}
