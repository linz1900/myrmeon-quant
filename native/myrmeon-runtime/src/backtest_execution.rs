//! Virtual IOC venue and delayed report delivery shared by both historical replay paths.
use super::{report_rows::{Capture, Rows}, reporting, BacktestConfig};
use myrmeon_core::core::EconomicCore;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{
    ApprovedOrderRef, DecisionReceipt, SpotFeePolicy, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{AccountId, AssetId, Digest, Product, Side};
use myrmeon_core::json::Json;
use myrmeon_core::perp::PerpLedger;
use myrmeon_core::replay::{Phase, ReplayScheduler, ScheduledEvent};
use myrmeon_core::simulation::{FeeSchedule, MatchStatus, SimulatedBook};
use myrmeon_core::time::{LogicalTime, MonoTime};

pub(super) const ARRIVAL: &str = "ORDER_ARRIVAL";
const EXPIRY: &str = "ORDER_VALIDITY_EXPIRED";
const VISIBLE: &str = "VENUE_REPORT_VISIBLE";
pub(super) const MODEL: &str = "SIMULATED_ARRIVAL_IOC";

fn time(ns: Option<i64>) -> Json {
    ns.map(Json::int).unwrap_or(Json::Null)
}

struct ReplayOrder {
    native_tif: Option<&'static str>,
    approved: ApprovedOrderRef,
    decision: String,
    scheduled_arrival: Option<i64>,
    arrival: Option<i64>,
    expiry: Option<i64>,
    visible: Option<i64>,
    scheduled_visibility: Option<i64>,
    disposition: Option<&'static str>,
    reports: Vec<VenueReport>,
    delivered: usize,
}

impl ReplayOrder {
    fn unknown_outcome(&self) -> bool {
        matches!(
            self.disposition,
            Some("OUTCOME_UNKNOWN_AFTER_EXECUTION_COVERAGE" | "NO_FRESH_EXECUTION_BOOK")
        )
    }
}

/// Only execution settings are shared. No synthetic Worker manifest is installed.
pub(super) struct ExecutionSpec {
    pub send_delay_ns: i64,
    pub fill_visibility_ns: i64,
    pub cut_deadline_ns: i64,
    pub order_deadline_ns: i64,
    pub independent_prediction_snapshots: bool,
    pub product: Product,
    pub perp_margin: myrmeon_core::perp::PerpMarginParams,
    pub account: String,
    pub base: String,
    pub quote: String,
    pub fee_bps: myrmeon_core::Bps,
    pub spot_fees: SpotFeePolicy,
    pub fill_limit: Option<u64>,
    pub allocations: Vec<(String,String,Cash)>,
    pub require_full: bool,
    pub prediction_tick: Option<Price>,
}

pub(super) struct ReplayExecution {
    config: ExecutionSpec,
    horizon: i64,
    market_horizon: i64,
    orders: Vec<ReplayOrder>,
    ordinal: u64,
    // Venue exposure begins at the match. The strategy's independent EconomicCore
    // cannot see that position or release its reservation until the report is delivered.
    venue_positions: PerpLedger,
    checked_marks: u64,
    missing_marks: u64,
    breach: Option<Json>,
    pub book: SimulatedBook,
    venue_fills: u64,
    pub fills: u64,
    pub quantity: Cash,
    pub fees: Cash,
    pub fill_log: Rows,
}

impl ReplayExecution {
    pub fn new(config: &BacktestConfig, horizon: i64, market_horizon: i64, capture: Capture) -> Result<Self> {
        Self::with_spec(ExecutionSpec {
            send_delay_ns: config.send_delay_ns, fill_visibility_ns: config.fill_visibility_ns,
            cut_deadline_ns: config.cut_deadline_ns,
            order_deadline_ns: config.manifest.order_deadline_ns
                .or_else(|| config.risk.as_ref().map(|risk| risk.order_deadline_ns)).unwrap_or(5_000_000_000),
            independent_prediction_snapshots: config.independent_prediction_snapshots,
            product: config.product, perp_margin: config.perp_margin,
            account: config.account.clone(), base: config.base.clone(), quote: config.quote.clone(),
            fee_bps: config.fee_bps, spot_fees: config.spot_fees.clone(), fill_limit: config.fill_limit,
            allocations: config.allocations.clone(), require_full: false, prediction_tick: None,
        }, horizon, market_horizon, capture)
    }

    pub(super) fn with_spec(config: ExecutionSpec, horizon: i64, market_horizon: i64, capture: Capture) -> Result<Self> {
        if config.send_delay_ns < 0 || config.fill_visibility_ns < 0 {
            return Err(EconError::InvalidInput(
                "replay delays must be nonnegative".into(),
            ));
        }
        Ok(Self {
            config,
            horizon,
            market_horizon,
            orders: Vec::new(),
            ordinal: 0,
            venue_positions: PerpLedger::new(),
            checked_marks: 0,
            missing_marks: 0,
            breach: None,
            book: SimulatedBook::default(),
            venue_fills: 0,
            fills: 0,
            quantity: Cash::ZERO,
            fees: Cash::ZERO,
            fill_log: Rows::new(capture),
        })
    }

    pub(super) fn use_prediction_rules(&mut self, rules: Option<&crate::market_adapter::SymbolRules>) -> Result<()> {
        if self.config.product == Product::PredictionClaim {
            self.config.prediction_tick = rules.and_then(|r| r.price_tick.as_deref()).map(Price::parse).transpose()?;
        }
        Ok(())
    }

    pub fn assumptions(&self, settings: Json) -> Json {
        let settings = settings
            .set("observation_basis", Json::str("ORIGINAL_LOCAL_OBSERVATION"))
            .set("execution_model", Json::str(MODEL))
            .set("send_delay_ns", Json::int(self.config.send_delay_ns))
            .set("fill_visibility_ns", Json::int(self.config.fill_visibility_ns))
            .set("event_order", Json::str("myrmeon-replay-order/1"))
            .set("same_time_policy", Json::str("Within a microstep, earlier orders arrive before recorded observations. Due simulated receipts precede recorded receipts. Same-time children follow all roots in causal microsteps."))
            .set("order_deadline", Json::str("INCLUSIVE_LATEST_ARRIVAL"))
            .set("cut_deadline_ns", Json::int(self.config.cut_deadline_ns))
            .set("order_validity_ns", Json::int(self.config.order_deadline_ns))
            .set("fill_pricing", Json::str("CROSS_MARKETABLE_LIMIT_AGAINST_REMAINING_VISIBLE_DEPTH_AT_ARRIVAL"))
            .set("simulated_liquidity", Json::str(myrmeon_core::simulation::LIQUIDITY_MODEL))
            .set("resting_order_queue_model", Json::Null)
            .set("execution_market_horizon_ns", Json::int(self.market_horizon))
            .set("report_horizon_ns", Json::int(self.horizon));
        let settings = if self.config.independent_prediction_snapshots {
            settings.set("snapshot_execution", Json::str("OBSERVED_SNAPSHOT_TIMESTAMP_ONLY"))
        } else {
            settings
        };
        if self.config.product == Product::Perpetual {
            settings.set("perp", self.config.perp_margin.to_json()
                .set("quantity_unit", Json::str("BASE_ASSET"))
                .set("contract_multiplier", Json::str("1"))
                .set("initial_margin_basis", Json::str("CHECK_AT_ADMISSION_AND_EACH_INCREASING_EXECUTION_PRICE"))
                .set("maintenance_basis", Json::str("POSTED_POSITION_MARGIN_PLUS_UNREALIZED_PNL_AT_FRESH_SAME_MARKET_PERP_MARK"))
                .set("breach_policy", Json::str("STOP_AT_FIRST_OBSERVED_BREACH"))
                .set("liquidation_execution_model", Json::Null)
                .set("funding_settlement_model", Json::Null))
        } else {
            settings
        }
    }

    fn schedule(
        &mut self,
        queue: &mut ReplayScheduler,
        parent: &ScheduledEvent,
        kind: &'static str,
        phase: Phase,
        at_ns: i64,
        order: usize,
        report: Option<usize>,
    ) -> Result<()> {
        if at_ns > self.horizon {
            return Ok(());
        }
        self.ordinal = self
            .ordinal
            .checked_add(1)
            .ok_or(EconError::Overflow("venue event ordinal"))?;
        let mut payload = Json::object().set("order", Json::int(order as i64));
        if let Some(index) = report {
            payload = payload.set("report", Json::int(index as i64));
        }
        let id = Digest::of_json(&Json::array(vec![
            Json::str(parent.key.event_id.hex()),
            Json::str(kind),
            Json::int(at_ns),
            payload.clone(),
        ]));
        let mut event =
            ScheduledEvent::child_at(parent, at_ns, kind, phase, 0, self.ordinal, id, payload)?;
        event.occurred_at_ns = Some(if kind == VISIBLE {
            parent.key.dispatch_ns
        } else {
            at_ns
        });
        event.available_at_ns = at_ns;
        queue.schedule(event)
    }

    pub fn admit_prediction(
        &mut self, queue: &mut ReplayScheduler, parent: &ScheduledEvent,
        receipt: &DecisionReceipt, original: &[myrmeon_core::event::Action],
    ) -> Result<()> {
        use myrmeon_core::event::Action;
        if receipt.order_refs.is_empty() { return Ok(()); }
        let start = self.orders.len();
        self.admit(queue, parent, receipt, true)?;
        let mut placed = original.iter().filter(|a| a.is_placement());
        let mismatch = || EconError::Unsupported("ambiguous prediction replay order correspondence");
        for row in &mut self.orders[start..] {
            if let Action::PlaceNative { side, instrument, price, qty, total_pusd, native_order, .. } =
                placed.next().ok_or_else(mismatch)? {
                let o = &row.approved;
                if *side != o.side || *instrument != o.instrument || *price != o.price || *qty != o.qty
                    || *total_pusd != o.buy_budget.map(|b| b.total) { return Err(mismatch()); }
                row.native_tif = Some(match native_order.order_type.as_str() {
                    "FAK" => "FAK",
                    "FOK" => "FOK",
                    _ => return Err(mismatch()),
                });
            }
        }
        if placed.next().is_some() { return Err(mismatch()); }
        Ok(())
    }

    pub fn admit(
        &mut self,
        queue: &mut ReplayScheduler,
        parent: &ScheduledEvent,
        receipt: &DecisionReceipt,
        simulate: bool,
    ) -> Result<()> {
        for approved in &receipt.order_refs {
            let index = self.orders.len();
            let arrival = if simulate {
                Some(
                    parent
                        .key
                        .dispatch_ns
                        .checked_add(self.config.send_delay_ns)
                        .ok_or(EconError::Overflow("replay order arrival"))?,
                )
            } else {
                None
            };
            self.orders.push(ReplayOrder {
                native_tif: None,
                approved: approved.clone(),
                decision: receipt.decision_key.clone(),
                scheduled_arrival: arrival,
                arrival: None,
                expiry: None,
                visible: None,
                scheduled_visibility: None,
                disposition: None,
                reports: Vec::new(),
                delivered: 0,
            });
            if let Some(arrival) = arrival {
                if arrival > approved.deadline_mono_ns {
                    // The deadline itself is legal. Expiry prevents matching, while the
                    // outstanding responsibility remains until an actual terminal receipt.
                    self.schedule(
                        queue,
                        parent,
                        EXPIRY,
                        Phase::CancelResult,
                        approved.deadline_mono_ns + 1,
                        index,
                        None,
                    )?;
                }
                self.schedule(
                    queue,
                    parent,
                    ARRIVAL,
                    Phase::VenueMatch,
                    arrival,
                    index,
                    None,
                )?;
            }
        }
        Ok(())
    }

    pub fn dispatch(
        &mut self,
        queue: &mut ReplayScheduler,
        event: &ScheduledEvent,
        at: &LogicalTime,
        core: &mut EconomicCore,
        book_available: bool,
        grid_violation: impl FnOnce(&ApprovedOrderRef) -> Result<Option<&'static str>>,
    ) -> Result<()> {
        let index = event.payload.int_field("order")? as usize;
        match event.kind.as_str() {
            ARRIVAL => {
                let order = self.orders[index].approved.clone();
                if !self.config.independent_prediction_snapshots
                    && at.ticks_ns > self.market_horizon && at.ticks_ns <= order.deadline_mono_ns
                {
                    // The transport clock is known. The venue outcome on an unrecorded
                    // market is unknown, so neither a fill nor a cancellation is inferred.
                    self.orders[index].arrival = Some(at.ticks_ns);
                    self.orders[index].disposition =
                        Some("OUTCOME_UNKNOWN_AFTER_EXECUTION_COVERAGE");
                    return Ok(());
                }
                let reason = if at.ticks_ns > order.deadline_mono_ns {
                    Some("ORDER_DEADLINE_EXPIRED")
                } else if !book_available && self.config.independent_prediction_snapshots {
                    Some("NO_SNAPSHOT_AT_ARRIVAL")
                } else if !book_available {
                    Some("NO_FRESH_EXECUTION_BOOK")
                } else {
                    grid_violation(&order)?
                };
                let (reports, disposition) = self.match_order(&order, index, at, reason)?;
                let visible = at
                    .ticks_ns
                    .checked_add(self.config.fill_visibility_ns)
                    .ok_or(EconError::Overflow("replay report visibility"))?;
                let count = reports.len();
                let row = &mut self.orders[index];
                row.arrival = Some(at.ticks_ns);
                row.scheduled_visibility = Some(visible);
                row.disposition = Some(disposition);
                row.reports = reports;
                for i in 0..count {
                    self.schedule(
                        queue,
                        event,
                        VISIBLE,
                        Phase::Observation,
                        visible,
                        index,
                        Some(i),
                    )?;
                }
            }
            EXPIRY => self.orders[index].expiry = Some(at.ticks_ns),
            VISIBLE => {
                let i = event.payload.int_field("report")? as usize;
                let row = &mut self.orders[index];
                if row.delivered != i {
                    return Err(EconError::Conflict {
                        what: "out-of-order simulated receipt",
                    });
                }
                let report = &row.reports[i];
                core.apply_report(report, at, &MonoTime::new("replay", at.ticks_ns))?;
                row.delivered += 1;
                row.visible = Some(at.ticks_ns);
                if report.native_trade_id.is_some() {
                    self.fills += 1;
                    self.quantity = self.quantity.checked_add(Cash::from(report.qty))?;
                    self.fees = self.fees.checked_add(report.fee)?;
                    self.fill_log
                        .push(fill_json(&row.approved, report, Some(at.ticks_ns)))?;
                }
            }
            _ => return Err(EconError::Unsupported("unknown replay execution event")),
        }
        Ok(())
    }

    fn match_order(
        &mut self,
        order: &ApprovedOrderRef,
        index: usize,
        at: &LogicalTime,
        rejection: Option<&'static str>,
    ) -> Result<(Vec<VenueReport>, &'static str)> {
        let quote = AssetId::new(&self.config.quote)?;
        let template = VenueReport {
            claim_position: None,
            venue: order.venue.clone(),
            account: AccountId::new(&self.config.account)?,
            instrument: order.instrument.clone(),
            venue_order_id: format!("replay-o{}", index + 1),
            client_order_id: order.client_order_id.as_str().to_owned(),
            native_trade_id: None,
            kind: VenueReportKind::Canceled,
            qty: Qty::ZERO,
            price: order.price,
            fee: Cash::ZERO,
            fee_asset: quote,
            gross_quote: None,
            time: at.clone(),
            provenance: "mc-replay-sim-venue".into(),
        };
        let native_tif = self.orders[index].native_tif;
        let rejection = if rejection.is_none() && native_tif.is_some() {
            use crate::polymarket::amounts::{wire_amounts, OrderTarget};
            let tick = self.config.prediction_tick.ok_or(EconError::Unsupported("missing prediction tick"))?;
            let target = match order.buy_budget {
                Some(b) => OrderTarget::BuyCollateral(b.max_principal),
                None => OrderTarget::Shares(order.side, order.qty),
            };
            wire_amounts(target, order.price, tick).is_err().then_some("PREDICTION_WIRE_GRID")
        } else { rejection };
        if let Some(reason) = rejection {
            let report = match reason {
                "ORDER_DEADLINE_EXPIRED" => VenueReport {
                    kind: VenueReportKind::Expired,
                    ..template
                },
                "NO_FRESH_EXECUTION_BOOK" => VenueReport {
                    kind: VenueReportKind::Unknown,
                    venue_order_id: String::new(),
                    ..template
                },
                _ => VenueReport {
                    kind: VenueReportKind::Rejected,
                    ..template
                },
            };
            return Ok((vec![report], reason));
        }
        if order.product == Product::Perpetual {
            match self.venue_positions.check_order(
                &order.strategy_instance,
                &order.instrument,
                order.side,
                Cash::from(order.qty),
                order.perp_options.reduce_only,
                order.perp_options.close_only,
            ) {
                Ok(()) => {}
                Err(EconError::LimitExceeded { rule, .. }) => {
                    return Ok((
                        vec![VenueReport {
                            kind: VenueReportKind::Rejected,
                            ..template
                        }],
                        rule,
                    ));
                }
                Err(other) => return Err(other),
            }
        }
        let fees = FeeSchedule { taker_bps: self.config.fee_bps };
        let ordinary_spot = order.product == Product::Spot && order.buy_budget.is_none();
        let outcome = match (order.product, order.buy_budget) {
            (Product::Spot, None) => self.book.quote_spot_ioc(
                order.side, order.price, order.qty, &fees, &self.config.spot_fees,
            )?,
            (Product::PredictionClaim, Some(budget)) => self.book.quote_prediction_budget(
                order.price, match self.config.prediction_tick {
                    Some(tick) => budget.on_prediction_grid(order.price, tick)?,
                    None => budget,
                }, &fees,
            )?,
            _ => self.book.quote_funded(order.side, order.price, order.qty, order.buy_budget, &fees)?,
        };
        // Quote before consuming depth. An unfilled FOK must leave every level intact.
        if (self.config.require_full || native_tif == Some("FOK")) && outcome.status != MatchStatus::Filled {
            return Ok((vec![template], "FOK_UNFILLED"));
        }
        let mut reports = Vec::new();
        let mut cumulative = Qty::ZERO;
        let count = outcome.fills.len();
        let mut disposition = outcome.status.as_str();
        if order.product == Product::PredictionClaim && outcome.status == MatchStatus::ZeroFilled {
            disposition = if order.buy_budget.is_some() && self.book.best_remaining_price(order.side).is_some_and(|p| p <= order.price) {
                "BELOW_EXECUTABLE_PRECISION"
            } else if self.book.best_remaining_price(order.side).is_some() {
                "LIMIT_OUTSIDE_VISIBLE_BOOK"
            } else {
                "NO_VISIBLE_CONTRA_LIQUIDITY"
            };
        }
        for (i, fill) in outcome.fills.into_iter().enumerate() {
            if order.product == Product::Perpetual
                && !self.can_post_margin(order, fill.qty, fill.price, fill.fee)?
            {
                disposition = "PERP_INSUFFICIENT_INITIAL_MARGIN_AT_ARRIVAL";
                break;
            }
            let mut report = VenueReport {
                kind: if i + 1 == count && outcome.status == MatchStatus::Filled {
                    VenueReportKind::Filled
                } else {
                    VenueReportKind::PartiallyFilled
                },
                native_trade_id: Some(format!("replay-t{}", self.venue_fills + 1)),
                price: fill.price,
                qty: fill.qty,
                // The ordinary Spot quote already allocated cumulative rounding
                // to each fill. Repricing these levels separately can create debt.
                fee: if ordinary_spot {
                    fill.fee
                } else {
                    fees.fill_fee(order.product, &self.config.spot_fees, &fill)?
                },
                gross_quote: if ordinary_spot || order.product == Product::PredictionClaim || order.buy_budget.is_some() {
                    Some(fill.principal)
                } else {
                    None
                },
                ..template.clone()
            };
            if self.config.spot_fees == SpotFeePolicy::Base {
                report.fee_asset = AssetId::new(&self.config.base)?;
            }
            if order.product == Product::Perpetual {
                self.venue_positions.settle_fill(
                    &order.strategy_instance,
                    &order.instrument,
                    self.config.perp_margin,
                    order.side,
                    Cash::from(fill.qty),
                    fill.price,
                    report.fee,
                    at.ticks_ns,
                )?;
            }
            self.book.consume_fill(order.side, fill.price, fill.qty)?;
            cumulative = cumulative.checked_add(fill.qty)?;
            self.venue_fills += 1;
            reports.push(report);
            if self.config.fill_limit == Some(self.venue_fills) && i + 1 < count {
                // The observed prefix is real within the simulation. Neither another
                // execution nor a terminal cancellation is known beyond a resource stop.
                return Ok((reports, "MATCH_INTERRUPTED_AT_FILL_LIMIT"));
            }
        }
        if reports
            .last()
            .is_none_or(|report| report.kind != VenueReportKind::Filled)
        {
            let kind = if reports.is_empty()
                && disposition == "PERP_INSUFFICIENT_INITIAL_MARGIN_AT_ARRIVAL"
            {
                VenueReportKind::Rejected
            } else {
                VenueReportKind::Canceled
            };
            reports.push(VenueReport {
                qty: cumulative,
                kind,
                ..template
            });
        }
        Ok((reports, disposition))
    }

    fn can_post_margin(
        &self,
        order: &ApprovedOrderRef,
        qty: Qty,
        price: Price,
        fee: Cash,
    ) -> Result<bool> {
        // This single-instrument venue starts with the strategy's own quote allocation.
        // Its fills, including those still in transit, determine its remaining collateral.
        let mut free = self
            .config
            .allocations
            .iter()
            .filter(|(id, asset, _)| {
                id == order.strategy_instance.as_str() && asset == &self.config.quote
            })
            .try_fold(Cash::ZERO, |sum, (_, _, amount)| sum.checked_add(*amount))?;
        if let Some(pos) = self
            .venue_positions
            .position(&order.strategy_instance, &order.instrument)
        {
            if (pos.is_long() && order.side == Side::Sell)
                || (pos.is_short() && order.side == Side::Buy)
            {
                return Ok(true);
            }
            free = free
                .checked_add(pos.realized_pnl)?
                .checked_sub(pos.margin)?
                .checked_sub(pos.fees_paid)?;
        }
        let required = self
            .config
            .perp_margin
            .initial_margin(price, Cash::from(qty))?
            .checked_add(fee)?;
        Ok(free >= required)
    }

    pub fn check_margin(&mut self, mark: Option<(Price, i64)>, at_ns: i64) -> Result<Option<Json>> {
        for (strategy, position) in self.venue_positions.open_positions() {
            let Some((price, visible)) = mark else {
                self.missing_marks += 1;
                continue;
            };
            self.checked_marks += 1;
            match position.check_maintenance(price, self.config.perp_margin) {
                Ok(()) => {}
                Err(EconError::LimitExceeded {
                    rule: "perp_maintenance_margin",
                    limit,
                    observed,
                }) => {
                    let detail = Json::object()
                        .set("at_ns", Json::int(at_ns))
                        .set("mark_available_at_ns", Json::int(visible))
                        .set("mark_price", Json::str(price.to_canonical()))
                        .set("strategy", Json::str(strategy.as_str()))
                        .set("instrument", Json::str(position.instrument.as_str()))
                        .set("position_qty", Json::str(position.qty.to_canonical()))
                        .set("posted_margin", Json::str(position.margin.to_canonical()))
                        .set("position_equity", Json::str(observed))
                        .set("maintenance_requirement", Json::str(limit))
                        .set("margin_params", self.config.perp_margin.to_json());
                    self.breach = Some(detail.clone());
                    return Ok(Some(detail));
                }
                Err(other) => return Err(other),
            }
        }
        Ok(None)
    }

    pub fn pending_fills(&self) -> u64 {
        self.venue_fills - self.fills
    }

    pub fn fill_limit_detail(&self, market_events: u64) -> Option<Json> {
        self.config
            .fill_limit
            .filter(|limit| self.venue_fills >= *limit)
            .map(|limit| {
                Json::object()
                    .set("limit", Json::int(limit as i64))
                    .set("venue_fills", Json::int(self.venue_fills as i64))
                    .set("reported_fills", Json::int(self.fills as i64))
                    .set("processed_events", Json::int(market_events as i64))
            })
    }

    pub fn economic_path_verified(&self) -> bool {
        self.breach.is_none()
            && self.missing_marks == 0
            && self.pending_fills() == 0
            && !self.orders.iter().any(ReplayOrder::unknown_outcome)
    }

    pub fn order_log<'b>(&'b self, core: &'b EconomicCore) -> impl Iterator<Item = Result<Json>> + 'b {
        self.orders
            .iter()
            .map(move |row| {
                let mut entry = reporting::order(core, &row.approved, row.visible)?;
                if let Some(tif) = row.native_tif {
                    entry = entry.set("simulated_native_tif", Json::str(tif));
                }
                Ok(entry
                    .set("decision", Json::str(&row.decision))
                    .set("price", Json::str(row.approved.price.to_canonical()))
                    .set("deadline_ns", Json::int(row.approved.deadline_mono_ns))
                    .set("scheduled_arrival_ns", time(row.scheduled_arrival))
                    .set("arrived_at_ns", time(row.arrival))
                    .set("validity_expired_at_ns", time(row.expiry))
                    .set(
                        "venue_disposition",
                        row.disposition.map(Json::str).unwrap_or(Json::Null),
                    )
                    .set(
                        "scheduled_report_visible_at_ns",
                        time(row.scheduled_visibility),
                    )
                    .set("report_visible_at_ns", time(row.visible)))
            })
    }

    pub fn summary(&self, core: &EconomicCore) -> Json {
        let mut pending = Vec::new();
        let mut not_arrived = 0;
        let mut pending_reports = 0;
        for row in &self.orders {
            if row.arrival.is_none() && row.scheduled_arrival.is_some() {
                not_arrived += 1;
            }
            for report in &row.reports[row.delivered..] {
                pending_reports += 1;
                if report.native_trade_id.is_some() {
                    pending.push(fill_json(&row.approved, report, None).set(
                        "scheduled_report_visible_at_ns",
                        time(row.scheduled_visibility),
                    ));
                }
            }
        }
        Json::object()
            .set("venue_fills", Json::int(self.venue_fills as i64))
            .set("reported_fills", Json::int(self.fills as i64))
            .set("orders_awaiting_arrival", Json::int(not_arrived))
            .set(
                "orders_with_unknown_venue_outcome",
                Json::int(
                    self.orders
                        .iter()
                        .filter(|row| row.unknown_outcome())
                        .count() as i64,
                ),
            )
            .set("reports_awaiting_visibility", Json::int(pending_reports))
            .set("unreported_venue_fills", Json::array(pending))
            .set(
                "open_order_obligations",
                Json::int(
                    core.orders()
                        .filter(|(_, order)| core.order_obligation_open(order))
                        .count() as i64,
                ),
            )
            .set("equity_basis", Json::str("STRATEGY_VISIBLE_REPORTS"))
            .set(
                "economic_path_verified_through_cutoff",
                Json::Bool(self.economic_path_verified()),
            )
            .set(
                "perp_maintenance",
                if self.config.product == Product::Perpetual {
                    Json::object()
                        .set(
                            "checked_position_observations",
                            Json::int(self.checked_marks as i64),
                        )
                        .set(
                            "observations_without_fresh_mark",
                            Json::int(self.missing_marks as i64),
                        )
                        .set("first_breach", self.breach.clone().unwrap_or(Json::Null))
                } else {
                    Json::Null
                },
            )
    }
}

fn fill_json(order: &ApprovedOrderRef, report: &VenueReport, visible: Option<i64>) -> Json {
    let row = Json::object()
        .set("client_order_id", Json::str(&report.client_order_id))
        .set("logical_order_id", Json::str(order.logical_order_id.hex()))
        .set("venue_order_id", Json::str(&report.venue_order_id))
        .set("instrument", Json::str(report.instrument.as_str()))
        .set("side", Json::str(order.side.as_str()))
        .set("source", Json::str(&report.provenance))
        .set(
            "native_trade_id",
            Json::str(report.native_trade_id.as_deref().unwrap_or_default()),
        )
        .set("qty", Json::str(report.qty.to_canonical()))
        .set("price", Json::str(report.price.to_canonical()))
        .set("fee", Json::str(report.fee.to_canonical()))
        .set("fee_asset", Json::str(report.fee_asset.as_str()))
        .set("at_ns", Json::int(report.time.ticks_ns))
        .set("visible_at_ns", time(visible));
    match report.gross_quote {
        Some(gross) => row.set("gross_quote", Json::str(gross.to_canonical())),
        None => row,
    }
}
