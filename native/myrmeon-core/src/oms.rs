//! Multi-order OMS for one risk domain. Economic fields are written only by the
//! Economic Core turn; transport fields (`attempt`, `venue_order_id`, `sent`) are
//! installed from actual-writer facts and never invent fills.

use crate::error::{EconError, Result};
use crate::event::{TransportKind, TransportFact, VenueReport, VenueReportKind};
use crate::fixed::{Cash, Price, Qty};
use crate::ids::{
    AssetId, ClientOrderId, Digest, InstrumentId, LogicalOrderId, Product, SendAttemptId, Side,
    StrategyId, VenueId,
};
use crate::json::Json;

pub const ORDER_STATE_SCHEMA: &str = "myrmeon-order-state/1";

/// Only a validated, fresh-connection controlled Spot placement response.
/// A query or client alias cannot supply this receipt.
pub const CONTROLLED_SPOT_PLACEMENT: &str = "binance:controlled-spot-placement/1";

/// A verified native OPEN with a previously booked partial fill. The
/// distinct provenance preserves replay of older UNKNOWN -> ACKED reports.
pub const RECOVERED_PARTIAL_OPEN: &str = "recovery-native-open:partial-v1";

/// Reserved for the authenticated Binance order lookup adapter after it
/// verifies a zero-execution original or an untriggered conditional parent.
pub const BINANCE_VERIFIED_ZERO_REJECTION: &str = "binance:reject:NONE:VERIFIED_ZERO_ORDER";
pub const BINANCE_VERIFIED_ALGO_REJECTION: &str = "binance:reject:NONE:VERIFIED_ZERO_PARENT";

pub(crate) fn zero_rejection_provenance(report: &VenueReport) -> bool {
    matches!(report.provenance.as_str(),
        BINANCE_VERIFIED_ZERO_REJECTION | BINANCE_VERIFIED_ALGO_REJECTION)
}

fn cash_json(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

fn cash_field(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

fn price_field(value: &Json, key: &str) -> Result<Price> {
    Price::parse(value.str_field(key)?)
}

fn digest_json(digest: &Digest) -> Json {
    Json::str(digest.hex())
}

fn digest_field(value: &Json, key: &str) -> Result<Digest> {
    Digest::parse_hex(value.str_field(key)?)
}

fn opt_digest_field(value: &Json, key: &str) -> Result<Option<Digest>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(Digest::parse_hex(v.as_str().ok_or_else(|| {
            EconError::InvalidJson(format!("{key} is not a string"))
        })?)?)),
    }
}

fn opt_str_field(value: &Json, key: &str) -> Result<Option<String>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_str()
                .ok_or_else(|| EconError::InvalidJson(format!("{key} is not a string")))?
                .to_string(),
        )),
    }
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

/// Legal order lifecycle states. Terminal states still accept verifiable late fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OrderState {
    Installed,
    Sent,
    Acked,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
    Expired,
    ProvenNotSent,
    Unknown,
}

impl OrderState {
    pub fn as_str(self) -> &'static str {
        match self {
            OrderState::Installed => "INSTALLED",
            OrderState::Sent => "SENT",
            OrderState::Acked => "ACKED",
            OrderState::PartiallyFilled => "PARTIALLY_FILLED",
            OrderState::Filled => "FILLED",
            OrderState::Canceled => "CANCELED",
            OrderState::Rejected => "REJECTED",
            OrderState::Expired => "EXPIRED",
            OrderState::ProvenNotSent => "PROVEN_NOT_SENT",
            OrderState::Unknown => "UNKNOWN",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderState::Filled
                | OrderState::Canceled
                | OrderState::Rejected
                | OrderState::Expired
                | OrderState::ProvenNotSent
        )
    }

    pub fn accepts_fill(self) -> bool {
        !matches!(self, OrderState::Rejected | OrderState::ProvenNotSent)
    }

    pub fn can_transition_to(self, next: OrderState) -> bool {
        use OrderState::*;
        if self == next {
            return true;
        }
        match self {
            Installed => matches!(
                next,
                Sent
                    | ProvenNotSent
                    | Rejected
                    | Acked
                    | PartiallyFilled
                    | Filled
                    | Canceled
                    | Expired
                    | Unknown
            ),
            Sent => matches!(
                next,
                Acked | PartiallyFilled | Filled | Rejected | Canceled | Expired | Unknown
            ),
            Acked => matches!(
                next,
                PartiallyFilled | Filled | Canceled | Expired | Unknown
            ),
            PartiallyFilled => matches!(next, PartiallyFilled | Filled | Canceled | Expired | Unknown),
            Unknown => matches!(next, Acked | PartiallyFilled | Filled | Canceled | Expired),
            Filled | Canceled | Rejected | Expired | ProvenNotSent => false,
        }
    }
}

/// One venue fill, deduplicated by composite native identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillRecord {
    pub claim_position: Option<crate::event::ClaimPosition>,
    pub gross_quote: Option<Cash>,
    pub native_trade_id: String,
    pub fill_digest: Digest,
    pub qty: Cash,
    pub price: Price,
    pub fee: Cash,
    pub fee_asset: AssetId,
    pub at_ns: i64,
    pub order_transaction_ns: Option<i64>,
    pub trade_occurrence_ns: Option<i64>,
    pub venue_order_id: String,
    pub source_report_digest: Digest,
}

impl FillRecord {
    pub fn to_state_json(&self) -> Json {
        let mut body = Json::object();
        if let Some(amount)=self.gross_quote {body=body.set("gross_quote",cash_json(amount));}
        if let Some(ns) = self.order_transaction_ns { body = body.set("order_transaction_ns", Json::int(ns)); }
        if let Some(ns) = self.trade_occurrence_ns { body = body.set("trade_occurrence_ns", Json::int(ns)); }
        crate::event::ClaimPosition::attach(body, self.claim_position)
            .set("native_trade_id", Json::str(self.native_trade_id.clone()))
            .set("fill_digest", digest_json(&self.fill_digest))
            .set("qty", cash_json(self.qty))
            .set("price", Json::str(self.price.to_canonical()))
            .set("fee", cash_json(self.fee))
            .set("fee_asset", Json::str(self.fee_asset.as_str()))
            .set("at_ns", Json::int(self.at_ns))
            .set("venue_order_id", Json::str(self.venue_order_id.clone()))
            .set(
                "source_report_digest",
                digest_json(&self.source_report_digest),
            )
    }

    pub fn from_state_json(value: &Json) -> Result<FillRecord> {
        Ok(FillRecord {
            claim_position: crate::event::ClaimPosition::read(value)?,
            gross_quote: value.get("gross_quote").map(|_|cash_field(value,"gross_quote")).transpose()?,
            native_trade_id: value.str_field("native_trade_id")?.to_string(),
            fill_digest: digest_field(value, "fill_digest")?,
            qty: cash_field(value, "qty")?,
            price: price_field(value, "price")?,
            fee: cash_field(value, "fee")?,
            fee_asset: AssetId::new(value.str_field("fee_asset")?)?,
            at_ns: value.int_field("at_ns")?,
            order_transaction_ns: value.get("order_transaction_ns").map(|_|value.int_field("order_transaction_ns")).transpose()?,
            trade_occurrence_ns: value.get("trade_occurrence_ns").map(|_|value.int_field("trade_occurrence_ns")).transpose()?,
            venue_order_id: value.str_field("venue_order_id")?.to_string(),
            source_report_digest: digest_field(value, "source_report_digest")?,
        })
    }
}

/// Economic + transport view of one logical order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderEntry {
    pub buy_budget: Option<crate::event::BuyBudget>,
    pub native_order: Option<crate::native_order::NativeOrder>,
    pub perp_estimate: Option<crate::perp_execution::PerpEstimate>,
    pub confirmed_working_price: Option<Price>,
    pub estimated_reserve_shortfall: Cash,
    pub estimated_fill_notional: Cash,
    pub estimated_position_epoch: Option<u64>,
    pub close_activation_qty: Option<Cash>,
    pub close_position_discrepancy: bool,
    pub close_authority_ref: Option<String>,
    /// Sum of observed principal, excluding fees, for collateral-budget orders.
    pub spent_principal: Cash,
    pub opportunity_occurrence: Option<String>,
    pub id: LogicalOrderId,
    pub client_order_id: ClientOrderId,
    pub strategy: StrategyId,
    pub venue: VenueId,
    pub instrument: InstrumentId,
    pub product: Product,
    pub side: Side,
    pub price: Price,
    pub qty: Cash,
    pub state: OrderState,
    pub filled_qty: Cash,
    pub fees: Cash,
    pub reserved_fee: Cash,
    pub reserved_cash: Cash,
    pub reserved_qty: Cash,
    pub released: Cash,
    pub created_logical_ns: i64,
    pub deadline_mono_ns: i64,
    pub auth_generation: u64,
    /// Perpetual-only flag: the order may only reduce the existing position.
    pub reduce_only: bool,
    /// Perpetual-only flag: the order must close the whole position (implies reduce-only).
    pub close_only: bool,
    pub attempt_id: Option<SendAttemptId>,
    pub cancel_attempt: Option<SendAttemptId>,
    pub cancel_transport: Option<TransportKind>,
    pub venue_order_id: Option<String>,
    pub fills: Vec<FillRecord>,
    pub writer_started: bool,
    pub handed_off: bool,
    pub terminal_cumulative_qty: Option<Cash>,
}

impl OrderEntry {
    #[allow(clippy::too_many_arguments)]
    pub fn install(
        id: LogicalOrderId,
        client_order_id: ClientOrderId,
        strategy: StrategyId,
        venue: VenueId,
        instrument: InstrumentId,
        product: Product,
        side: Side,
        price: Price,
        qty: Cash,
        reserved_cash: Cash,
        reserved_qty: Cash,
        created_logical_ns: i64,
        deadline_mono_ns: i64,
        auth_generation: u64,
    ) -> OrderEntry {
        OrderEntry::install_with_flags(
            id,
            client_order_id,
            strategy,
            venue,
            instrument,
            product,
            side,
            price,
            qty,
            reserved_cash,
            reserved_qty,
            created_logical_ns,
            deadline_mono_ns,
            auth_generation,
            false,
            false,
        )
    }

    /// Install with explicit perpetual reduce-only/close-only intent.
    #[allow(clippy::too_many_arguments)]
    pub fn install_with_flags(
        id: LogicalOrderId,
        client_order_id: ClientOrderId,
        strategy: StrategyId,
        venue: VenueId,
        instrument: InstrumentId,
        product: Product,
        side: Side,
        price: Price,
        qty: Cash,
        reserved_cash: Cash,
        reserved_qty: Cash,
        created_logical_ns: i64,
        deadline_mono_ns: i64,
        auth_generation: u64,
        reduce_only: bool,
        close_only: bool,
    ) -> OrderEntry {
        OrderEntry {
            opportunity_occurrence: None,
            id,
            client_order_id,
            strategy,
            venue,
            instrument,
            product,
            side,
            price,
            qty,
            state: OrderState::Installed,
            reserved_fee: Cash::ZERO,
            buy_budget: None,
            native_order: None,
            perp_estimate: None,
            confirmed_working_price: None,
            estimated_reserve_shortfall: Cash::ZERO,
            estimated_fill_notional: Cash::ZERO,
            estimated_position_epoch: None,
            close_activation_qty: None,
            close_position_discrepancy: false,
            close_authority_ref: None,
            spent_principal: Cash::ZERO,
            filled_qty: Cash::ZERO,
            fees: Cash::ZERO,
            reserved_cash,
            reserved_qty,
            released: Cash::ZERO,
            created_logical_ns,
            deadline_mono_ns,
            auth_generation,
            reduce_only,
            close_only,
            attempt_id: None,
            cancel_attempt: None,
            cancel_transport: None,
            venue_order_id: None,
            fills: Vec::new(),
            writer_started: false,
            handed_off: false,
            terminal_cumulative_qty: None,
        }
    }

    pub fn remaining_qty(&self) -> Cash {
        self.qty.checked_sub(self.filled_qty).unwrap_or(Cash::ZERO).max(Cash::ZERO)
    }

    /// A terminal cumulative report can precede its individual fills.
    pub(crate) fn outstanding_qty(&self) -> Result<Cash> {
        let target = if self.is_open() {
            self.close_activation_qty.unwrap_or(self.qty)
        } else {
            self.terminal_cumulative_qty.unwrap_or(self.filled_qty)
        };
        Ok(target.checked_sub(self.filled_qty)?.max(Cash::ZERO))
    }

    pub fn is_open(&self) -> bool {
        !self.state.is_terminal()
    }

    pub(crate) fn is_resting_prediction(&self) -> bool {
        self.venue.as_str() == "polymarket" && self.product == Product::PredictionClaim
            && self.native_order.as_ref().is_some_and(|n| matches!(n.order_type.as_str(), "GTC" | "GTD"))
    }

    /// Local transport eligibility only. Each attempt still requires fresh authority.
    pub fn can_start_cancel_attempt(&self) -> bool {
        self.is_open() && match (self.cancel_attempt, self.cancel_transport) {
            (None, None) | (Some(_), Some(TransportKind::CancelProvenNotSent)) => true,
            (Some(_), Some(TransportKind::CancelRefusedOpen)) => {
                self.is_resting_prediction() && self.terminal_cumulative_qty.is_none()
                    && matches!(self.state, OrderState::Acked | OrderState::PartiallyFilled)
                    && self.filled_qty < self.qty
            }
            _ => false,
        }
    }

    pub fn has_fill(&self, native_trade_id: &str) -> Option<&FillRecord> {
        self.fills
            .iter()
            .find(|f| f.native_trade_id == native_trade_id)
    }

    pub fn transition(&mut self, next: OrderState) -> Result<()> {
        if self.state == next {
            return Ok(());
        }
        if !self.state.can_transition_to(next) {
            return Err(EconError::InvalidTransition {
                from: self.state.as_str(),
                to: next.as_str(),
            });
        }
        self.state = next;
        Ok(())
    }

    // A zero-prefix writer denial has a real Gateway sequence. The local
    // channel-refusal id is valid only for the separate Core disposition.
    pub(crate) fn unsent_identity(&self, fact: &TransportFact) -> bool {
        fact.kind == TransportKind::ProvenNotSent && self.unsent_writer(fact)
    }

    fn unsent_writer(&self, fact: &TransportFact) -> bool {
        use crate::core::{local_not_sent_writer_id, LocalNotSentReason, LOCAL_NOT_SENT_WRITER_SUFFIX};
        if fact.logical_order_id != self.id
            || fact.attempt_id != SendAttemptId::derive(self.id, self.auth_generation, 0)
            || fact.writer_id.trim().is_empty()
            || !(1..=i64::MAX as u64).contains(&fact.writer_sequence)
            || fact.clock.boot_namespace.trim().is_empty()
            || fact.clock.ticks_ns < 0
            || fact.wire_digest == Digest::ZERO
        {
            return false;
        }
        if fact.writer_id.ends_with(LOCAL_NOT_SENT_WRITER_SUFFIX) {
            fact.kind == TransportKind::ProvenNotSent
                && fact.writer_id == local_not_sent_writer_id(&self.id)
                && fact.writer_sequence == 1
                && fact.causal_ref.is_some_and(|d| d != Digest::ZERO)
                && [
                    LocalNotSentReason::WriterQueueFull,
                    LocalNotSentReason::WriterChannelClosed,
                    LocalNotSentReason::SealedBeforeHandoff,
                ]
                .iter()
                .any(|reason| reason.wire_digest() == fact.wire_digest)
        } else {
            fact.causal_ref.is_none()
        }
    }

    // Only the first placement attempt can establish non-delivery. The order
    // retains the generation it was approved under even after a grant changes.
    pub(crate) fn check_unsent(&self, fact: &TransportFact) -> Result<()> {
        if self.state != OrderState::Installed
            || self.writer_started
            || self.handed_off
            || self.attempt_id.is_some()
            || self.venue_order_id.is_some()
            || !self.fills.is_empty()
            || self.cancel_attempt.is_some()
            || self.cancel_transport.is_some()
            || self.terminal_cumulative_qty.is_some()
            || !self.filled_qty.is_zero()
            || !self.fees.is_zero()
            || !self.released.is_zero()
            || !self.unsent_writer(fact)
        {
            return Err(EconError::Conflict { what: "unverified placement non-delivery" });
        }
        Ok(())
    }

    /// Install an actual-writer transport fact. One-shot: a second `WRITER_STARTED`
    /// for the same logical order is rejected.
    pub fn install_transport(&mut self, fact: &TransportFact) -> Result<()> {
        if fact.logical_order_id != self.id {
            return Err(EconError::InvalidInput("transport fact order mismatch".into()));
        }
        match fact.kind {
            TransportKind::WriterStarted => {
                if matches!(
                    self.state,
                    OrderState::ProvenNotSent | OrderState::Rejected
                ) {
                    return Err(EconError::InvalidTransition {
                        from: self.state.as_str(),
                        to: OrderState::Sent.as_str(),
                    });
                }
                if self.writer_started {
                    return Err(EconError::DuplicateConflict {
                        key: format!("writer-start:{}", self.id.hex()),
                    });
                }
                self.writer_started = true;
                self.attempt_id = Some(fact.attempt_id);
                // A venue report may arrive before the local writer-return fact (early
                // fill/ack). Record the fact without downgrading an advanced state.
                if self.state == OrderState::Installed {
                    self.transition(OrderState::Sent)?;
                }
            }
            TransportKind::HandedOff => {
                if !self.writer_started {
                    return Err(EconError::InvalidInput(
                        "handoff without writer start".into(),
                    ));
                }
                self.handed_off = true;
            }
            TransportKind::ProvenNotSent => {
                self.check_unsent(fact)?;
                self.transition(OrderState::ProvenNotSent)?;
            }
            TransportKind::PossiblySent => {
                if !self.writer_started {
                    return Err(EconError::InvalidInput(
                        "possibly-sent without writer start".into(),
                    ));
                }
                if !self.state.is_terminal() {
                    self.transition(OrderState::Unknown)?;
                }
            }
            TransportKind::WriteFailed | TransportKind::StopClosed => {
                if !self.writer_started {
                    self.check_unsent(fact)?;
                    self.transition(OrderState::ProvenNotSent)?;
                } else {
                    self.transition(OrderState::Unknown)?;
                }
            }
            TransportKind::CancelRequested => {}
            TransportKind::CancelRefusedOpen => {
                return Err(EconError::Conflict { what: "OPEN after refusal requires verified Core evidence" });
            }
            TransportKind::CancelRefused => {
                if self.cancel_attempt != Some(fact.attempt_id)
                    || self.cancel_transport != Some(TransportKind::CancelWriterStarted)
                    || self.venue.as_str() != "polymarket" || self.product != Product::PredictionClaim
                    || fact.wire_digest != fact.attempt_id.0 || fact.causal_ref.is_some()
                {
                    return Err(EconError::Conflict { what: "invalid cancellation refusal" });
                }
                // A racing terminal fact keeps its own economic effect.
                self.cancel_transport = Some(fact.kind);
            }
            kind @ (TransportKind::CancelWriterStarted
            | TransportKind::CancelHandedOff
            | TransportKind::CancelPossiblySent
            | TransportKind::CancelProvenNotSent) => {
                if self.cancel_attempt != Some(fact.attempt_id)
                    || !matches!(
                        (self.cancel_transport, kind),
                        (
                            None,
                            TransportKind::CancelWriterStarted | TransportKind::CancelProvenNotSent
                        ) | (
                            Some(TransportKind::CancelWriterStarted),
                            TransportKind::CancelHandedOff | TransportKind::CancelPossiblySent
                        )
                    )
                {
                    return Err(EconError::Conflict {
                        what: "invalid cancellation attempt or transport sequence",
                    });
                }
                // DELETE transport never changes the original order or releases its reserve.
                self.cancel_transport = Some(kind);
            }
        }
        Ok(())
    }

    /// Validate the order-local part of a signed Binance rejection. Only the
    /// native adapter verifies the lookup itself. Core also checks the account,
    /// native index, settlement currency and pending execution evidence.
    pub fn accepts_verified_zero_rejection(&self, report: &VenueReport) -> bool {
        if report.kind != VenueReportKind::Rejected || self.venue.as_str() != "binance"
            || report.venue != self.venue || report.instrument != self.instrument
            || report.client_order_id != self.client_order_id.as_str()
            || report.native_trade_id.is_some() || report.gross_quote.is_some()
            || !report.qty.is_zero() || !report.price.is_zero() || !report.fee.is_zero()
            || report.time.ticks_ns <= 0
            || !self.fills.is_empty() || !self.filled_qty.is_zero() || !self.fees.is_zero()
            || !self.estimated_fill_notional.is_zero() || !self.spent_principal.is_zero()
            || self.close_activation_qty.is_some() || self.close_position_discrepancy
            || self.venue_order_id.as_ref().is_some_and(|id| id != &report.venue_order_id)
        {
            return false;
        }
        let state_ok = match self.state {
            OrderState::Sent | OrderState::Unknown => self.terminal_cumulative_qty.is_none(),
            OrderState::Acked => self.venue_order_id.is_some() && self.terminal_cumulative_qty.is_none(),
            OrderState::Rejected => self.venue_order_id.is_some() && self.terminal_cumulative_qty == Some(Cash::ZERO),
            _ => false,
        };
        if !state_ok || !self.writer_started || self.attempt_id.is_none()
            || self.native_order.as_ref().is_some_and(|terms| terms.exchange_order_count() != 1) {
            return false;
        }
        let terms = self.native_order.as_ref().map(|terms| terms.order_type.as_str());
        let conditional = match (self.product, terms) {
            (Product::Perpetual, Some("STOP" | "STOP_MARKET" | "TAKE_PROFIT" | "TAKE_PROFIT_MARKET" | "TRAILING_STOP_MARKET")) => true,
            (Product::Perpetual, None | Some("LIMIT" | "MARKET")) | (Product::Spot, _) => false,
            _ => return false,
        };
        let digits = match (conditional, report.provenance.as_str()) {
            (true, BINANCE_VERIFIED_ALGO_REJECTION) => report.venue_order_id.strip_prefix("algo:"),
            (false, BINANCE_VERIFIED_ZERO_REJECTION) => Some(report.venue_order_id.as_str()),
            _ => None,
        };
        digits.is_some_and(|s| s.parse::<i64>().is_ok_and(|id| id > 0 && id.to_string() == s))
    }

    /// Apply a venue report. Returns `false` when the report was an exact duplicate.
    pub fn apply_report(&mut self, report: &VenueReport) -> Result<bool> {
        self.apply_report_counting_fee(report, true)
    }

    pub(crate) fn apply_report_counting_fee(
        &mut self,
        report: &VenueReport,
        count_quote_fee: bool,
    ) -> Result<bool> {
        if report.venue != self.venue || report.instrument != self.instrument {
            return Err(EconError::InvalidInput("report scope mismatch".into()));
        }
        let native = (!report.venue_order_id.is_empty()).then_some(&report.venue_order_id);
        if native.is_none() && (!matches!(report.kind, VenueReportKind::Rejected | VenueReportKind::Unknown)
            || report.native_trade_id.is_some() || !report.qty.is_zero() || !report.fee.is_zero()
            || report.client_order_id != self.client_order_id.as_str()
            || (report.kind == VenueReportKind::Rejected && self.venue_order_id.is_some())) {
            return Err(EconError::InvalidInput("missing native order identity for economic report".into()));
        }
        if self.venue_order_id.as_ref().zip(native).is_some_and(|(prior, observed)| prior != observed) {
            return Err(EconError::Conflict { what: "venue order id mismatch" });
        }
        if zero_rejection_provenance(report) {
            if !self.accepts_verified_zero_rejection(report) {
                return Err(EconError::Conflict { what: "invalid Binance zero-execution rejection" });
            }
            if self.state == OrderState::Rejected {
                return Ok(false);
            }
            // ACKED and UNKNOWN never acquire a generic transition to REJECTED.
            self.state = OrderState::Rejected;
            self.venue_order_id = native.cloned();
            self.terminal_cumulative_qty = Some(Cash::ZERO);
            return Ok(true);
        }
        match report.kind {
            VenueReportKind::Accepted => {
                if report.provenance == RECOVERED_PARTIAL_OPEN {
                    // Correct only the working state. The fills and native
                    // binding must already be present in the replayed order.
                    if !matches!(self.state, OrderState::Unknown | OrderState::Acked)
                        || self.client_order_id.as_str() != report.client_order_id
                        || self.venue_order_id.as_ref() != native || self.terminal_cumulative_qty.is_some()
                        || !self.filled_qty.is_positive() || self.filled_qty >= self.qty
                        || self.fills.iter().any(|f| f.venue_order_id != report.venue_order_id)
                        || self.fills.iter().try_fold(Cash::ZERO, |sum, f| sum.checked_add(f.qty))? != self.filled_qty
                        || report.native_trade_id.is_some() || report.gross_quote.is_some()
                        || !report.qty.is_zero() || !report.price.is_zero() || !report.fee.is_zero()
                    {
                        return Err(EconError::Conflict { what: "recovered OPEN differs from booked partial" });
                    }
                    self.transition(OrderState::PartiallyFilled)?;
                    return Ok(true);
                }
                if report.provenance == "binance:close-child"
                    && self.native_order.as_ref().is_some_and(|terms| terms.close_position == Some(true)) {
                    let activation_qty = Cash::from(report.qty);
                    if self.close_activation_qty.is_some_and(|prior| prior != activation_qty) || activation_qty < self.filled_qty {
                        return Err(EconError::Conflict { what: "conflicting triggered close-position quantity" });
                    }
                    self.close_activation_qty = Some(activation_qty);
                    self.close_position_discrepancy = activation_qty != self.qty;
                }
                // A late ACK supplies native identity after an earlier fill or terminal.
                if self.state != OrderState::PartiallyFilled && !self.state.is_terminal() {
                    self.transition(OrderState::Acked)?;
                }
                self.venue_order_id = Some(report.venue_order_id.clone());
                Ok(true)
            }
            VenueReportKind::Rejected => {
                self.transition(OrderState::Rejected)?;
                self.venue_order_id = native.cloned();
                self.terminal_cumulative_qty = Some(self.terminal_cumulative_qty.unwrap_or_default().max(self.filled_qty));
                Ok(true)
            }
            VenueReportKind::FilledCumulative => {
                let qty=Cash::from(report.qty);
                if self.product!=Product::PredictionClaim || report.native_trade_id.is_some() || !qty.is_positive() || qty!=self.filled_qty ||
                    self.venue_order_id.as_ref()!=native || !report.fee.is_zero() || report.gross_quote.is_some() {
                    return Err(EconError::InvalidInput("completion requires independently settled cumulative shares".into()));
                }
                if self.state!=OrderState::Filled {self.transition(OrderState::Filled)?;}
                self.terminal_cumulative_qty=Some(qty);
                Ok(true)
            }
            VenueReportKind::Canceled | VenueReportKind::Expired => {
                let reported = Cash::from(report.qty);
                if reported.is_negative() {
                    return Err(EconError::InvalidInput("negative executed cumulative quantity".into()));
                }
                if !self.state.is_terminal() {
                    self.transition(if report.kind == VenueReportKind::Canceled {
                        OrderState::Canceled
                    } else {
                        OrderState::Expired
                    })?;
                }
                self.venue_order_id = native.cloned();
                self.terminal_cumulative_qty = Some(
                    self.terminal_cumulative_qty.unwrap_or_default().max(self.filled_qty).max(reported)
                );
                Ok(true)
            }
            VenueReportKind::Unknown => {
                if !self.state.is_terminal() {
                    self.transition(OrderState::Unknown)?;
                }
                if let Some(id) = native { self.venue_order_id = Some(id.clone()); }
                Ok(true)
            }
            VenueReportKind::PartiallyFilled | VenueReportKind::Filled => {
                let native_id = report.native_trade_id.clone().ok_or_else(|| {
                    EconError::InvalidInput("fill report without native trade id".into())
                })?;
                if let Some(existing) = self.has_fill(&native_id) {
                    // Same native id, same content is a duplicate; different content conflicts.
                    let digest = report.report_digest();
                    if existing.source_report_digest == digest {
                        return Ok(false);
                    }
                    return Err(EconError::DuplicateConflict {
                        key: format!("fill:{}", native_id),
                    });
                }
                if !self.state.accepts_fill() {
                    return Err(EconError::InvalidTransition {
                        from: self.state.as_str(),
                        to: "FILL",
                    });
                }
                if report.qty.is_zero() {
                    return Err(EconError::InvalidInput("zero-quantity fill".into()));
                }
                let filled_after = self.filled_qty.checked_add(Cash::from(report.qty))?;
                let spent=if let Some(budget)=self.buy_budget {
                    let principal=report.gross_quote.ok_or(EconError::NotFound{what:"actual fill quote consideration"})?;
                    if !principal.is_positive() {return Err(EconError::InvalidInput("non-positive quote consideration".into()));}
                    let spent=self.spent_principal.checked_add(principal)?;
                    let total = spent.checked_add(self.fees)?
                        .checked_add(if count_quote_fee { report.fee } else { Cash::ZERO })?;
                    if spent>budget.max_principal || total>budget.total {
                        return Err(EconError::LimitExceeded{rule:"observed_buy_exceeds_funded_budget",
                            limit:budget.total.to_canonical(),observed:total.to_canonical()});
                    }
                    Some(spent)
                } else {None};
                let order_qty = self.close_activation_qty.unwrap_or(self.qty);
                if self.buy_budget.is_none() && filled_after > order_qty {
                    return Err(EconError::LimitExceeded {
                        rule: "overfill",
                        limit: order_qty.to_canonical(),
                        observed: filled_after.to_canonical(),
                    });
                }
                self.venue_order_id = Some(report.venue_order_id.clone());
                self.fills.push(FillRecord {
                    claim_position: report.claim_position,
                    gross_quote: report.gross_quote,
                    native_trade_id: native_id,
                    fill_digest: report.report_digest(),
                    qty: Cash::from(report.qty),
                    price: report.price,
                    fee: report.fee,
                    fee_asset: report.fee_asset.clone(),
                    at_ns: report.time.ticks_ns,
                    order_transaction_ns: (report.provenance == "binance:spot-full:order-transact-time").then_some(report.time.ticks_ns),
                    trade_occurrence_ns: (report.provenance == "binance:myTrades:trade-time").then_some(report.time.ticks_ns),
                    venue_order_id: report.venue_order_id.clone(),
                    source_report_digest: report.report_digest(),
                });
                self.filled_qty = filled_after;
                if self.perp_estimate.is_some() {
                    self.estimated_fill_notional = self.estimated_fill_notional.checked_add(report.price.mul_qty_ceil(report.qty)?)?;
                }
                if let Some(n)=spent {self.spent_principal=n;}
                if let Some(lower_bound) = &mut self.terminal_cumulative_qty {
                    *lower_bound = (*lower_bound).max(filled_after);
                }
                if count_quote_fee {
                    self.fees = self.fees.checked_add(report.fee)?;
                }
                if report.kind == VenueReportKind::Filled || self.buy_budget.is_none() && filled_after == order_qty {
                    if self.state.can_transition_to(OrderState::Filled) {
                        self.transition(OrderState::Filled)?;
                    }
                    // A verifiable late fill still installs after a terminal cancel/expiry.
                    self.terminal_cumulative_qty = Some(self.terminal_cumulative_qty.unwrap_or_default().max(self.filled_qty));
                } else if self.state != OrderState::PartiallyFilled
                    && !self.state.is_terminal()
                {
                    self.transition(OrderState::PartiallyFilled)?;
                }
                Ok(true)
            }
        }
    }

    /// Whether all terminal fills are accounted for and the reservation may be released.
    pub fn terminal_fills_complete(&self) -> bool {
        match self.terminal_cumulative_qty {
            Some(cumulative) => cumulative == self.filled_qty,
            None => !self.is_open(),
        }
    }

    /// Release the remaining reservation exactly once.
    ///
    /// Spot buy and every perpetual order reserve the quote asset; spot sell reserves base.
    pub fn release_remaining(&mut self) -> Result<Cash> {
        let quote_side = self.product == Product::Perpetual || self.side == Side::Buy;
        let remaining = if quote_side {
            self.reserved_cash
        } else {
            self.reserved_qty
        };
        if remaining.is_zero() {
            return Ok(Cash::ZERO);
        }
        if quote_side {
            self.reserved_cash = Cash::ZERO;
        } else {
            self.reserved_qty = Cash::ZERO;
        }
        self.released = self.released.checked_add(remaining)?;
        Ok(remaining)
    }

    pub fn consumed_reservation(&mut self, amount: Cash) -> Result<()> {
        let quote_side = self.product == Product::Perpetual || self.side == Side::Buy;
        if quote_side {
            if self.reserved_cash < amount {
                return Err(EconError::LimitExceeded {
                    rule: "reserved_cash",
                    limit: self.reserved_cash.to_canonical(),
                    observed: amount.to_canonical(),
                });
            }
            self.reserved_cash = self.reserved_cash.checked_sub(amount)?;
        } else {
            if self.reserved_qty < amount {
                return Err(EconError::LimitExceeded {
                    rule: "reserved_qty",
                    limit: self.reserved_qty.to_canonical(),
                    observed: amount.to_canonical(),
                });
            }
            self.reserved_qty = self.reserved_qty.checked_sub(amount)?;
        }
        Ok(())
    }

    pub fn qty_as_qty(&self) -> Result<Qty> {
        crate::ledger::cash_to_qty(self.qty)
    }

    pub fn perp_position_side(&self) -> Result<crate::perp::PositionSide> {
        self.native_order.as_ref().map(crate::native_order::NativeOrder::perp_position_side)
            .transpose().map(|value| value.unwrap_or_default())
    }

    /// Full economic + transport snapshot of one order (durable replay support).
    pub fn to_state_json(&self) -> Json {
        let row = Json::object();
        let row = self.native_order.as_ref().map_or_else(Json::object, |terms| terms.write(row));
        let row = match &self.perp_estimate {
            Some(estimate) => estimate.write(row),
            None => row,
        };
        let row = if let Some(price) = self.confirmed_working_price {
            row.set("confirmed_working_price", Json::str(price.to_canonical()))
        } else { row };
        let row = if self.estimated_reserve_shortfall.is_positive() {
            row.set("estimated_reserve_shortfall", cash_json(self.estimated_reserve_shortfall))
        } else { row };
        let row = if self.estimated_fill_notional.is_positive() {
            row.set("estimated_fill_notional", cash_json(self.estimated_fill_notional))
        } else { row };
        let row = if let Some(epoch) = self.estimated_position_epoch {
            row.set("estimated_position_epoch", Json::int(epoch as i64))
        } else { row };
        let row = if let Some(id) = self.cancel_attempt {
            row.set("cancel_attempt", Json::str(id.hex())).set(
                "cancel_transport",
                self.cancel_transport
                    .map(|k| Json::str(k.as_str()))
                    .unwrap_or(Json::Null),
            )
        } else {
            row
        };
        let row = if self.reserved_fee.is_zero() {
            row
        } else {
            row.set("reserved_fee", cash_json(self.reserved_fee))
        };
        let row = if let Some(origin)=&self.opportunity_occurrence {row.set("opportunity_occurrence",Json::str(origin.clone()))} else {row};
        let row=match self.buy_budget {Some(b)=>b.write_for(self.product, row).set("spent_principal",cash_json(self.spent_principal)),None if self.spent_principal.is_positive()=>row.set("spent_principal",cash_json(self.spent_principal)),None=>row};
        let row = if let Some(qty) = self.close_activation_qty {
            row.set("close_activation_qty", cash_json(qty)).set("close_position_discrepancy", Json::Bool(self.close_position_discrepancy))
        } else { row };
        let row = if let Some(reference) = &self.close_authority_ref {
            row.set("close_authority_ref", Json::str(reference))
        } else { row };
        row.set("schema", Json::str(ORDER_STATE_SCHEMA))
            .set("id", digest_json(&self.id.0))
            .set("client_order_id", Json::str(self.client_order_id.as_str()))
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("venue", Json::str(self.venue.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("product", Json::str(self.product.as_str()))
            .set("side", Json::str(self.side.as_str()))
            .set("price", Json::str(self.price.to_canonical()))
            .set("qty", cash_json(self.qty))
            .set("state", Json::str(self.state.as_str()))
            .set("filled_qty", cash_json(self.filled_qty))
            .set("fees", cash_json(self.fees))
            .set("reserved_cash", cash_json(self.reserved_cash))
            .set("reserved_qty", cash_json(self.reserved_qty))
            .set("released", cash_json(self.released))
            .set("created_logical_ns", Json::int(self.created_logical_ns))
            .set("deadline_mono_ns", Json::int(self.deadline_mono_ns))
            .set(
                "auth_generation",
                Json::int(self.auth_generation as i64),
            )
            .set("reduce_only", Json::Bool(self.reduce_only))
            .set("close_only", Json::Bool(self.close_only))
            .set(
                "attempt_id",
                match self.attempt_id {
                    Some(id) => digest_json(&id.0),
                    None => Json::Null,
                },
            )
            .set(
                "venue_order_id",
                match &self.venue_order_id {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "fills",
                Json::array(self.fills.iter().map(FillRecord::to_state_json).collect()),
            )
            .set("writer_started", Json::Bool(self.writer_started))
            .set("handed_off", Json::Bool(self.handed_off))
            .set(
                "terminal_cumulative_qty",
                match self.terminal_cumulative_qty {
                    Some(value) => cash_json(value),
                    None => Json::Null,
                },
            )
    }

    pub fn from_state_json(value: &Json) -> Result<OrderEntry> {
        let schema = value.str_field("schema")?;
        if schema != ORDER_STATE_SCHEMA {
            return Err(EconError::Unsupported("order state schema"));
        }
        let fills = value
            .get("fills")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing fills".into()))?
            .iter()
            .map(FillRecord::from_state_json)
            .collect::<Result<Vec<_>>>()?;
        let terminal_cumulative_qty = match value.get("terminal_cumulative_qty") {
            None | Some(Json::Null) => None,
            Some(v) => Some(Cash::parse(v.as_str().ok_or_else(|| {
                EconError::InvalidJson("terminal qty is not a string".into())
            })?)?),
        };
        let mut order = OrderEntry {
            buy_budget: crate::event::BuyBudget::read(value)?,
            native_order: crate::native_order::NativeOrder::read(value)?,
            perp_estimate: crate::perp_execution::PerpEstimate::read(value)?,
            confirmed_working_price: value.config_str("confirmed_working_price")?.map(Price::parse).transpose()?,
            estimated_reserve_shortfall: value.config_str("estimated_reserve_shortfall")?.map(Cash::parse).transpose()?.unwrap_or_default(),
            estimated_fill_notional: value.config_str("estimated_fill_notional")?.map(Cash::parse).transpose()?.unwrap_or_default(),
            estimated_position_epoch: value.config_integer_in("estimated_position_epoch", 0, i64::MAX)?.map(|v| v as u64),
            close_activation_qty: value.config_str("close_activation_qty")?.map(Cash::parse).transpose()?,
            close_position_discrepancy: value.config_bool("close_position_discrepancy")?.unwrap_or_default(),
            close_authority_ref: value.config_str("close_authority_ref")?.map(str::to_owned),
            spent_principal: value.get("spent_principal").map(|_|cash_field(value,"spent_principal")).transpose()?.unwrap_or_default(),
            opportunity_occurrence: value.get("opportunity_occurrence").map(|_|value.str_field("opportunity_occurrence").map(str::to_owned)).transpose()?,
            id: LogicalOrderId(digest_field(value, "id")?),
            client_order_id: ClientOrderId::from_encoded(value.str_field("client_order_id")?)?,
            strategy: StrategyId::new(value.str_field("strategy")?)?,
            venue: VenueId::new(value.str_field("venue")?)?,
            instrument: InstrumentId::new(value.str_field("instrument")?)?,
            product: Product::parse(value.str_field("product")?)?,
            side: Side::parse(value.str_field("side")?)?,
            price: price_field(value, "price")?,
            qty: cash_field(value, "qty")?,
            state: order_state_parse(value.str_field("state")?)?,
            filled_qty: cash_field(value, "filled_qty")?,
            fees: cash_field(value, "fees")?,
            reserved_fee: value
                .get("reserved_fee")
                .map(|_| cash_field(value, "reserved_fee"))
                .transpose()?
                .unwrap_or(Cash::ZERO),
            reserved_cash: cash_field(value, "reserved_cash")?,
            reserved_qty: cash_field(value, "reserved_qty")?,
            released: cash_field(value, "released")?,
            created_logical_ns: value.int_field("created_logical_ns")?,
            deadline_mono_ns: value.int_field("deadline_mono_ns")?,
            auth_generation: value.int_field("auth_generation")? as u64,
            reduce_only: value.bool_field("reduce_only")?,
            close_only: value.bool_field("close_only")?,
            attempt_id: opt_digest_field(value, "attempt_id")?.map(SendAttemptId),
            cancel_attempt: opt_digest_field(value, "cancel_attempt")?.map(SendAttemptId),
            cancel_transport: opt_str_field(value, "cancel_transport")?
                .as_deref()
                .map(TransportKind::parse)
                .transpose()?,
            venue_order_id: opt_str_field(value, "venue_order_id")?,
            fills,
            writer_started: value.bool_field("writer_started")?,
            handed_off: value.bool_field("handed_off")?,
            terminal_cumulative_qty,
        };
        if order.cancel_transport.is_some_and(|kind| {
            !matches!(
                kind,
                TransportKind::CancelWriterStarted
                    | TransportKind::CancelHandedOff
                    | TransportKind::CancelPossiblySent
                    | TransportKind::CancelProvenNotSent
                    | TransportKind::CancelRefused
                    | TransportKind::CancelRefusedOpen
            )
        }) || (order.cancel_transport.is_some() && order.cancel_attempt.is_none())
            || (matches!(order.cancel_transport, Some(TransportKind::CancelRefused | TransportKind::CancelRefusedOpen))
                && (order.venue.as_str() != "polymarket" || order.product != Product::PredictionClaim))
            || (order.cancel_transport == Some(TransportKind::CancelRefusedOpen) && !order.is_resting_prediction())
        {
            return Err(EconError::InvalidJson(
                "invalid cancel transport on restored order".into(),
            ));
        }
        // Early snapshots indexed an empty string for pre-acceptance rejections.
        if order.venue_order_id.as_deref() == Some("") {
            if !matches!(order.state, OrderState::Rejected | OrderState::Unknown) || !order.fills.is_empty() {
                return Err(EconError::InvalidJson("empty native identity for accepted order".into()));
            }
            order.venue_order_id = None;
        }
        if order.filled_qty.is_negative()
            || order.reserved_cash.is_negative()
            || order.reserved_qty.is_negative()
            || order.released.is_negative()
        {
            return Err(EconError::InvalidJson("negative order accounting".into()));
        }
        let venue_close = order.native_order.as_ref().is_some_and(|terms| terms.close_position == Some(true));
        if venue_close != order.close_authority_ref.as_ref().is_some_and(|reference| !reference.trim().is_empty())
            || order.close_activation_qty.is_some_and(|qty| !venue_close || qty.is_negative() || order.filled_qty > qty)
            || order.close_position_discrepancy != order.close_activation_qty.is_some_and(|qty| qty != order.qty)
        {
            return Err(EconError::InvalidJson("inconsistent native close-position authority or activation".into()));
        }
        if order.perp_estimate.as_ref().is_some_and(|estimate| order.product != Product::Perpetual || estimate.price != order.price)
            || order.confirmed_working_price.is_some_and(|price| !price.is_positive() || order.perp_estimate.is_none())
            || order.estimated_reserve_shortfall.is_negative() || order.estimated_fill_notional.is_negative()
        {
            return Err(EconError::InvalidJson("inconsistent perpetual order estimate state".into()));
        }
        if let Some(b)=order.buy_budget {
            let sum=order.fills.iter().try_fold(Cash::ZERO,|a,f| a.checked_add(f.gross_quote.ok_or(EconError::NotFound{what:"budget fill principal"})?))?;
            let valid_product = order.product == Product::PredictionClaim || order.product == Product::Spot
                && order.native_order.as_ref().and_then(|terms| terms.quote_order_qty) == Some(b.max_principal);
            if !valid_product || order.side!=Side::Buy || !order.qty.is_zero() || order.spent_principal!=sum ||
                sum>b.max_principal || sum.checked_add(order.fees)?>b.total {return Err(EconError::InvalidJson("inconsistent funded buy history".into()));}
        } else if order.native_order.as_ref().is_some_and(|terms| terms.quote_order_qty.is_some()) {
            return Err(EconError::InvalidJson("Spot quote-sized order lost its funded principal".into()));
        }
        if order.close_only && !order.reduce_only {
            return Err(EconError::InvalidJson(
                "close-only order without reduce-only".into(),
            ));
        }
        Ok(order)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::LogicalOrderId;
    use crate::time::{LogicalTime, TimelineId};

    fn order() -> OrderEntry {
        let decision = crate::ids::DecisionKey {
            strategy_id: StrategyId::new("s1").unwrap(),
            strategy_version: "1".into(),
            trigger_digest: Digest::from_bytes([1u8; 32]),
            predecessor_revision: 0,
            decision_slot: crate::ids::DecisionSlot(0),
        };
        let id = LogicalOrderId::derive(
            &decision,
            crate::ids::ActionIndex(0),
            &VenueId::new("sim").unwrap(),
            &InstrumentId::new("BTCUSDT").unwrap(),
            Side::Buy,
        );
        OrderEntry::install(
            id,
            ClientOrderId::new("acct.run.s1", 1).unwrap(),
            StrategyId::new("s1").unwrap(),
            VenueId::new("sim").unwrap(),
            InstrumentId::new("BTCUSDT").unwrap(),
            Product::Spot,
            Side::Buy,
            Price::parse("100").unwrap(),
            Cash::parse("2").unwrap(),
            Cash::parse("200.02").unwrap(),
            Cash::ZERO,
            10,
            5000,
            1,
        )
    }

    fn report(kind: VenueReportKind, qty: &str, trade: Option<&str>) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: crate::ids::AccountId::new("acct").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: "v-1".into(),
            client_order_id: "acct.run.s1-1".into(),
            native_trade_id: trade.map(|t| t.to_string()),
            kind,
            qty: Qty::parse(qty).unwrap(),
            price: Price::parse("100").unwrap(),
            fee: Cash::parse("0.1").unwrap(),
            fee_asset: AssetId::new("USDT").unwrap(),
            time: LogicalTime::new(TimelineId::new("tl").unwrap(), 20),
            provenance: "venue".into(),
        }
    }

    #[test]
    fn claim_position_is_optional_and_bound_to_the_native_log() {
        use crate::event::ClaimPosition;
        let tx = "ab".repeat(32);
        let id = format!("137:0x{tx}:0");
        let mut fill = report(VenueReportKind::PartiallyFilled, "1", Some(&id));
        fill.venue = VenueId::new("polymarket").unwrap();
        let legacy = fill.to_json();
        assert!(legacy.get("claim_position_v1").is_none());
        assert_eq!(VenueReport::from_json(&legacy).unwrap().to_json(), legacy);
        let position = ClaimPosition { height: u64::MAX, log_index: 0, block_hash: Digest::of(b"block") };
        fill.claim_position = Some(position);
        let row = fill.to_json();
        assert_eq!(VenueReport::from_json(&row).unwrap(), fill);
        for bad in [
            format!("1:0x{tx}:0"), format!("137:0x{tx}:1"), format!("137:0x{tx}:00"),
            format!("137:0x{}:0", tx.to_uppercase()), format!("137:0x{}:0", "0".repeat(64)),
            "137:0xab:0".into(), format!("137:0x{tx}:0:1"),
        ] {
            assert!(VenueReport::from_json(&row.clone().set("native_trade_id", Json::str(bad))).is_err());
        }
        assert!(ClaimPosition { height: 0, ..position }.validate(&id).is_err());
        assert!(ClaimPosition { block_hash: Digest::ZERO, ..position }.validate(&id).is_err());
        assert!(VenueReport::from_json(&row.set("claim_position_v1", Json::Null)).is_err());
    }

    #[test]
    fn lifecycle_and_partial_fill() {
        let mut entry = order();
        let fact = TransportFact {
            writer_id: "gw".into(),
            writer_sequence: 1,
            attempt_id: SendAttemptId::derive(entry.id, 1, 0),
            logical_order_id: entry.id,
            kind: TransportKind::WriterStarted,
            wire_digest: Digest::from_bytes([2u8; 32]),
            clock: crate::time::MonoTime::new("boot", 10),
            causal_ref: None,
        };
        entry.install_transport(&fact).unwrap();
        assert!(entry.install_transport(&fact).is_err(), "one-shot violated");
        entry.apply_report(&report(VenueReportKind::Accepted, "0", None)).unwrap();
        entry
            .apply_report(&report(VenueReportKind::PartiallyFilled, "1", Some("t1")))
            .unwrap();
        assert_eq!(entry.state, OrderState::PartiallyFilled);
        assert_eq!(entry.remaining_qty(), Cash::parse("1").unwrap());
        // Duplicate fill is a no-op, conflicting content is rejected.
        assert!(!entry
            .apply_report(&report(VenueReportKind::PartiallyFilled, "1", Some("t1")))
            .unwrap());
        // Overfill rejected.
        assert!(entry
            .apply_report(&report(VenueReportKind::Filled, "2", Some("t2")))
            .is_err());
        entry
            .apply_report(&report(VenueReportKind::Filled, "1", Some("t2")))
            .unwrap();
        assert_eq!(entry.state, OrderState::Filled);
        assert!(entry.terminal_fills_complete());
    }

    #[test]
    fn cancel_with_incomplete_fills_keeps_reservation() {
        let mut entry = order();
        entry.transition(OrderState::Sent).unwrap();
        entry
            .apply_report(&report(VenueReportKind::PartiallyFilled, "1", Some("t1")))
            .unwrap();
        entry
            .apply_report(&report(VenueReportKind::Canceled, "1.5", None))
            .unwrap();
        assert_eq!(entry.state, OrderState::Canceled);
        assert!(!entry.terminal_fills_complete());
        // Late real fill still installs and completes the terminal accounting.
        entry
            .apply_report(&report(VenueReportKind::Filled, "0.5", Some("t2")))
            .unwrap();
        assert!(entry.terminal_fills_complete());
        let released = entry.release_remaining().unwrap();
        assert_eq!(released, Cash::parse("200.02").unwrap());
        assert_eq!(entry.release_remaining().unwrap(), Cash::ZERO);
    }

    #[test]
    fn proven_not_sent_cannot_be_sent() {
        let mut entry = order();
        let fact = TransportFact {
            writer_id: "gw".into(),
            writer_sequence: 1,
            attempt_id: SendAttemptId::derive(entry.id, 1, 0),
            logical_order_id: entry.id,
            kind: TransportKind::ProvenNotSent,
            wire_digest: Digest::from_bytes([3u8; 32]),
            clock: crate::time::MonoTime::new("boot", 10),
            causal_ref: None,
        };
        entry.install_transport(&fact).unwrap();
        assert_eq!(entry.state, OrderState::ProvenNotSent);
        assert!(!entry.state.accepts_fill());
        let start = TransportFact {
            kind: TransportKind::WriterStarted,
            ..fact
        };
        assert!(entry.install_transport(&start).is_err());
    }

    #[test]
    fn transition_table_is_enforced() {
        assert!(OrderState::Installed.can_transition_to(OrderState::Sent));
        // An early real fill can arrive before the local writer return is installed.
        assert!(OrderState::Installed.can_transition_to(OrderState::Filled));
        assert!(!OrderState::Filled.can_transition_to(OrderState::Canceled));
        assert!(OrderState::Unknown.can_transition_to(OrderState::Filled));
        assert!(OrderState::PartiallyFilled.can_transition_to(OrderState::Expired));
    }
}
