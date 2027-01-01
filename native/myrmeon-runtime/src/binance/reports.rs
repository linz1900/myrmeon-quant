use super::{conflict, invalid, NativeOrder, Scope};
use myrmeon_core::error::Result;
use myrmeon_core::event::{VenueReport, VenueReportKind as Kind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{AssetId, Product, Side};
use myrmeon_core::json::Json;
use myrmeon_core::time::LogicalTime;
use std::collections::BTreeMap;

mod rejection;

// Closed set of definitive placement failures. -2010 also covers duplicate
// client IDs. Only this exact Spot refusal disambiguates the balance case.
pub(super) fn rejection_reason(product: Product, code: i64, body: &Json) -> Option<&'static str> {
    Some(match code {
        -1013 => "INVALID_REQUEST",
        -1021 => "INVALID_TIMESTAMP",
        -1022 => "INVALID_SIGNATURE",
        -1100 | -1102 => "INVALID_PARAMETER",
        -1111 => "INVALID_PRECISION",
        -1116 => "INVALID_ORDER_TYPE",
        -1121 => "INVALID_SYMBOL",
        -2010 if product == Product::Spot && body.get("msg").and_then(Json::as_str)
            == Some("Account has insufficient balance for requested action.") => "INSUFFICIENT_BALANCE",
        -2014 | -2015 => "CREDENTIAL_OR_PERMISSION",
        -2019 => "INSUFFICIENT_MARGIN",
        -2021 => "WOULD_TRIGGER_IMMEDIATELY",
        -2022 => "REDUCE_ONLY_REJECTED",
        -4061 => "POSITION_SIDE_MISMATCH",
        -4062 => "REDUCE_ONLY_CONFLICT",
        -4120 => "ORDER_TYPE_UNSUPPORTED",
        _ => return None,
    })
}

// A verified REJECTED order status proves rejection independently of its code.
fn status_rejection(product: Product, body: &Json) -> String {
    match body.int_field("code") {
        Ok(code) if code < 0 => format!("binance:reject:{code}:{}", rejection_reason(product, code, body).unwrap_or("ORDER_REJECTED")),
        _ => "binance:reject:NONE:ORDER_REJECTED".into(),
    }
}

fn id(value: &Json, key: &str) -> Result<i64> {
    let n = value.int_field(key)?;
    if n < 0 {
        return Err(invalid("negative native identity"));
    }
    Ok(n)
}

pub(super) fn time_ns(ms: i64) -> Result<i64> {
    if ms < 0 {
        return Err(invalid("negative Binance timestamp"));
    }
    ms.checked_mul(1_000_000)
        .ok_or_else(|| invalid("invalid Binance timestamp"))
}

// Accept extra trailing decimal zeroes, but never round an external fill into the kernel.
pub(super) fn decimal<'a>(value: &'a Json, key: &str) -> Result<&'a str> {
    let s = value.str_field(key)?;
    if let Some((_, fraction)) = s.split_once('.') {
        if fraction.len() > 8 {
            return Ok(s.trim_end_matches('0'));
        }
    }
    Ok(s)
}

#[derive(Clone, PartialEq)]
struct Fill {
    id: i64,
    allocation: bool,
    qty: Qty,
    price: Price,
    fee: Cash,
    asset: AssetId,
    ns: i64,
    native_time: bool,
    gross_quote: Option<Cash>,
    completed_order: bool,
}

impl Fill {
    fn parse(value: &Json, native_id_field: &str, ns: i64, order: &NativeOrder, working_price: Option<Price>) -> Result<Self> {
        let fill = Self {
            id: id(value, native_id_field)?,
            allocation: native_id_field == "allocationId",
            qty: Qty::parse(decimal(value, "qty")?)?,
            price: Price::parse(decimal(value, "price")?)?,
            fee: Cash::parse(decimal(value, "commission")?)?,
            asset: AssetId::new(value.str_field("commissionAsset")?)?,
            ns,
            native_time: matches!(native_id_field, "id" | "allocationId"),
            gross_quote: None,
            completed_order: false,
        };
        if !fill.qty.is_positive()
            || !fill.price.is_positive()
            || fill.fee.is_negative()
            || working_price.is_some_and(|limit| match order.side {
                Side::Buy => fill.price > limit,
                Side::Sell => fill.price < limit,
            })
        {
            return Err(conflict("invalid execution or price outside approved limit"));
        }
        Ok(fill)
    }
    fn same_trade(&self, other: &Self) -> bool {
        // FULL uses order transactTime. myTrades supplies the native trade time.
        self.qty == other.qty
            && self.price == other.price
            && self.fee == other.fee
            && self.asset == other.asset
            && self.gross_quote.zip(other.gross_quote).is_none_or(|(a,b)|a==b)
            && (!self.native_time || !other.native_time || self.ns == other.ns)
    }
}

/// Volatile constraints for one original order. This carries no authority to
/// change an OMS binding or route a child query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RejectionConstraints {
    original: Option<i64>,
    child: Option<i64>,
    rejection_blocked: bool,
    execution: rejection::ExecutionBounds,
    trigger_seen: bool,
}

pub(super) struct Tracker {
    pub order: NativeOrder,
    pub native_id: Option<i64>,
    pub algo_id: Option<i64>,
    pub list_id: Option<i64>,
    pub children: Vec<Tracker>,
    pub list_evidence: Option<Box<super::order_list::ListEvidence>>,
    pub signed_list_open: bool,
    list_rescan: Option<i64>,
    pub cumulative: Qty,
    pub accounted: Qty,
    pub terminal: bool,
    // True only after a signed lookup of the standalone order, never an
    // identity ACK, a pending transition, a list child or a USD-M parent.
    signed_spot_open: bool,
    // An extra constraint for matching an already bound USD-M order
    // against a complete reverse inventory, never a standalone OPEN.
    pub(super) signed_usdm_open: bool,
    // The venue chooses its own USD-M child identifier and can replace
    // a canceled Spot leg ID. Keep only the last validated signed echo.
    pub(super) signed_child_client: Option<String>,
    pub unknown_reported: bool,
    pub trade_cursor: Option<i64>,
    pub allocation_cursor: Option<i64>,
    pub allocation_scan_done: bool,
    pub child_cursor: usize,
    fills: BTreeMap<(bool, i64), Fill>,
    missing_trade_times: usize,
    pub terminal_status: Option<(Kind, Qty)>,
    // A cold lookup without full history constrains the next signed
    // observation. It must not mark this new tracker as already terminal.
    pub(super) required_terminal: Option<(Kind, Qty)>,
    close_child_qty: Option<Qty>,
    rejection_blocked: bool,
    rejection_candidate: Option<i64>,
    execution: rejection::ExecutionBounds,
    // Only a new signed order lookup supplies the total for this trade scan.
    required_quote: Option<Cash>,
    accounted_quote: Cash,
    trigger_seen: bool,
    child_candidate: Option<i64>,
    pub(super) working_price: Option<Price>,
    awaiting_working_price_report: Option<(i64, Qty)>,
    deferred_terminal: Option<VenueReport>,
}

/// A later timeout invalidates the cached equality of cumulative and
/// accounted. Re-read the complete signed Spot history one page per turn
/// without discarding the prior native fills or lowering the witnessed total.
pub(super) struct InterruptedSpotRead {
    probe: Tracker,
    reports: Vec<VenueReport>,
    minimum: Qty,
    terminal: Option<(Kind, Qty)>,
}

impl InterruptedSpotRead {
    pub(super) fn new(previous: &Tracker) -> Box<Self> {
        let mut probe = Tracker::new(previous.order.clone());
        probe.native_id = previous.native_id;
        probe.retain_rejection_constraints(previous);
        Box::new(Self { probe, reports: Vec::new(), minimum: previous.cumulative, terminal: None })
    }

    pub(super) fn reset(&mut self) {
        let mut probe = Tracker::new(self.probe.order.clone());
        probe.native_id = self.probe.native_id;
        probe.retain_rejection_constraints(&self.probe);
        self.probe = probe;
        self.reports.clear();
    }

    pub(super) fn poll(&mut self, client: &super::Client, previous: &mut Tracker) -> Result<Option<Vec<VenueReport>>> {
        let fresh = &mut self.probe;
        fresh.signed_spot_open = false;
        let read = client.poll(fresh, &mut self.reports);
        // A signed higher total or terminal still constrains the next attempt
        // when this attempt fails partway through its trade pages.
        if fresh.cumulative < self.minimum || self.terminal.is_some() && fresh.terminal_status != self.terminal {
            return Err(conflict("interrupted Binance order regressed"));
        }
        self.minimum = fresh.cumulative;
        self.terminal = fresh.terminal_status;
        read?;
        if !fresh.complete() && !fresh.verified_spot_open() {
            if (fresh.terminal || fresh.signed_spot_open) && super::recovery::more_history(fresh) {
                return Ok(None);
            }
            return Err(invalid("interrupted Binance order history unresolved"));
        }
        if previous.native_id.is_none() || fresh.native_id != previous.native_id
            || fresh.accounted != fresh.cumulative || fresh.accounted > fresh.order.qty
            || fresh.accounted == fresh.order.qty && fresh.terminal_status != Some((Kind::Filled, fresh.accounted))
            || self.reports.iter().any(|r| r.kind == Kind::Accepted) {
            return Err(conflict("interrupted Binance order identity or total changed"));
        }
        for (key, booked) in &previous.fills {
            let Some(row) = fresh.fills.get(key) else {
                return Err(conflict("booked Binance execution missing after interruption"));
            };
            if !row.native_time || !row.same_trade(booked) || booked.gross_quote.is_some_and(|q| row.gross_quote != Some(q)) {
                return Err(conflict("booked Binance execution changed after interruption"));
            }
        }
        // Keep timing and payment upgrades. An actual new execution changes
        // the economic state itself, so it must not be followed by an ACK.
        self.reports.retain(|row| {
            let Some(id) = &row.native_trade_id else { return true; };
            let (allocation, number) = id.strip_prefix("sor:").map_or((false, id.as_str()), |n| (true, n));
            !number.parse::<i64>().ok().and_then(|n| previous.fills.get(&(allocation, n)))
                .is_some_and(|prior| prior.native_time)
        });
        if fresh.verified_spot_open() && fresh.accounted == previous.accounted
            && !(client.scope.live && previous.fills.values().any(|f| f.gross_quote.is_none())) {
            let mut ack = fresh.report(&client.scope, Kind::Accepted, crate::jsonutil::now_ns(),
                myrmeon_core::oms::RECOVERED_PARTIAL_OPEN);
            ack.price = Price::ZERO;
            self.reports.push(ack);
        }
        std::mem::swap(previous, fresh);
        Ok(Some(std::mem::take(&mut self.reports)))
    }
}

impl Tracker {
    pub fn new(order: NativeOrder) -> Self {
        Self {
            order,
            native_id: None,
            algo_id: None,
            list_id: None,
            children: Vec::new(),
            list_evidence: None,
            signed_list_open: false,
            list_rescan: None,
            cumulative: Qty::ZERO,
            accounted: Qty::ZERO,
            terminal: false,
            signed_spot_open: false,
            signed_usdm_open: false,
            signed_child_client: None,
            unknown_reported: false,
            trade_cursor: None, allocation_cursor: None, allocation_scan_done: false, child_cursor: 0,
            fills: BTreeMap::new(),
            missing_trade_times: 0,
            terminal_status: None,
            required_terminal: None,
            close_child_qty: None,
            rejection_blocked: false,
            rejection_candidate: None,
            execution: rejection::ExecutionBounds::default(),
            required_quote: None,
            accounted_quote: Cash::ZERO,
            trigger_seen: false,
            child_candidate: None,
            working_price: None,
            awaiting_working_price_report: None,
            deferred_terminal: None,
        }
    }

    /// Identity checks can succeed before a denial or trigger status fails.
    /// These candidates restrict other claims but cannot route a query.
    pub(super) fn provisional_claims(&self) -> (Option<i64>, Option<i64>) {
        (self.rejection_candidate, self.child_candidate)
    }

    pub(super) fn rejection_constraints(&self) -> RejectionConstraints {
        let algo = self.order.terms.algo;
        let mut execution = self.execution;
        execution.seen |= self.cumulative.is_positive() || self.accounted.is_positive() || !self.fills.is_empty();
        RejectionConstraints {
            original: self.rejection_candidate,
            child: self.child_candidate.or(if algo { self.native_id } else { None }),
            rejection_blocked: self.rejection_blocked,
            execution,
            trigger_seen: self.trigger_seen || algo && self.native_id.is_some(),
        }
    }

    pub(super) fn apply_rejection_constraints(&mut self, prior: RejectionConstraints) {
        self.rejection_candidate = self.rejection_candidate.or(prior.original);
        self.child_candidate = self.child_candidate.or(prior.child);
        self.rejection_blocked |= prior.rejection_blocked;
        self.execution.merge(prior.execution);
        self.trigger_seen |= prior.trigger_seen;
    }

    pub(super) fn retain_rejection_constraints(&mut self, previous: &Self) {
        self.apply_rejection_constraints(previous.rejection_constraints());
    }

    /// Lack of a writer fact disables only rejection. Prior execution or
    /// activation also rules out a later zero-execution parent ending.
    pub(super) fn constrain_resumed_rejection(&mut self, order: &myrmeon_core::oms::OrderEntry) {
        use myrmeon_core::oms::OrderState;
        self.rejection_blocked |= !order.writer_started || order.attempt_id.is_none()
            || !matches!(order.state, OrderState::Unknown | OrderState::Sent | OrderState::Acked)
            || order.state == OrderState::Acked && order.venue_order_id.is_none()
            || order.terminal_cumulative_qty.is_some() || !order.fees.is_zero();
        self.trigger_seen |= order.close_activation_qty.is_some() || order.close_position_discrepancy;
        self.execution.seen |= !order.filled_qty.is_zero() || !order.fills.is_empty()
            || !order.spent_principal.is_zero() || !order.estimated_fill_notional.is_zero();
    }

    pub fn restore_identity(&mut self, durable_id: &str) -> Result<()> {
        let value = if self.order.terms.algo {
            durable_id.strip_prefix("algo:").ok_or_else(|| invalid("invalid durable Binance algo order ID"))?
        } else if let Some(kind) = self.order.terms.list_kind() {
            durable_id.split_once(':').filter(|(tag, _)| *tag == kind.tag()).map(|(_, id)| id)
                .ok_or_else(|| invalid("invalid durable Binance order list ID"))?
        } else {
            durable_id
        };
        let value: i64 = value.parse().map_err(|_| invalid("invalid durable Binance order ID"))?;
        if value < 0 {
            return Err(invalid("negative durable Binance order ID"));
        }
        if self.order.terms.algo {
            self.algo_id = Some(value);
        } else if self.order.terms.list_kind().is_some() {
            self.list_id = Some(value);
        } else {
            self.native_id = Some(value);
        }
        Ok(())
    }

    pub fn algo_response(
        &mut self, scope: &Scope, body: &Json, reports: &mut Vec<VenueReport>, signed_lookup: bool,
    ) -> Result<()> {
        let (algo_id, child) = self.algo_link(body)?;
        self.note_trigger(body, algo_id, child);
        let status = body.str_field("algoStatus")?;
        if child.is_none() && matches!(status, "REJECTED" | "CANCELED" | "EXPIRED" | "EXPIRED_IN_MATCH")
            && (self.trigger_seen || self.execution.seen || self.child_candidate.is_some())
        {
            return Err(conflict("Binance parent ending cannot exclude child or execution"));
        }
        if status == "REJECTED" {
            if !signed_lookup {
                return Err(invalid("conditional rejection requires a signed parent lookup"));
            }
            self.verify_rejection(scope, body, algo_id, true)?;
        } else if self.terminal_status.is_some_and(|(kind, _)| kind == Kind::Rejected) {
            return Err(conflict("Binance parent changed after verified rejection"));
        }
        let ns = time_ns(body.int_field("updateTime").or_else(|_| body.int_field("createTime"))?)?;
        let terminal = match (status, child) {
            ("NEW" | "TRIGGERING", None) => None,
            ("CANCELED", None) if body.get("actualOrderId").is_some() => Some(Kind::Canceled),
            ("EXPIRED" | "EXPIRED_IN_MATCH", None) if body.get("actualOrderId").is_some() => Some(Kind::Expired),
            ("REJECTED", None) if body.get("actualOrderId").is_some() => Some(Kind::Rejected),
            ("TRIGGERING" | "TRIGGERED" | "FINISHED" | "EXPIRED" | "CANCELED", Some(_)) => None,
            _ => return Err(invalid("unresolved Binance algo status")),
        };
        if child.is_none() && self.required_terminal.is_some_and(|seen| Some(seen) != terminal.map(|k| (k, Qty::ZERO))) {
            return Err(conflict("Binance parent terminal differs from cold lookup"));
        }
        let first = self.algo_id.is_none();
        self.algo_id = Some(algo_id);
        self.native_id = child;
        self.signed_usdm_open = signed_lookup && child.is_none() && status == "NEW"
            && body.str_field("actualOrderId") == Ok("") && !self.trigger_seen
            && !self.execution.seen && self.child_candidate.is_none();
        if first && terminal != Some(Kind::Rejected) {
            let mut report = self.report(scope, Kind::Accepted, ns, "binance:algo-order");
            if self.order.terms.approved.price_match.is_some() || self.order.terms.close_position() {
                report.price = Price::ZERO;
            }
            reports.push(report);
        }
        // Only an untriggered terminal parent can settle the order with zero fills.
        // Once a child exists, use its authoritative order/trade records.
        if let Some(kind) = terminal {
            if self.terminal_status.is_none() {
                let mut report = self.report(scope, kind, ns, "binance:algo-order");
                if kind == Kind::Rejected {
                    report.provenance = myrmeon_core::oms::BINANCE_VERIFIED_ALGO_REJECTION.into();
                    report.price = Price::ZERO;
                }
                reports.push(report);
            }
            self.terminal = true;
            self.terminal_status = Some((kind, Qty::ZERO));
        }
        Ok(())
    }

    pub fn algo_link(&self, body: &Json) -> Result<(i64, Option<i64>)> {
        let algo_id = id(body, "algoId")?;
        let terms = &self.order.terms;
        let approved = &terms.approved;
        if algo_id <= 0 || self.algo_id.is_some_and(|prior| prior != algo_id)
            || self.rejection_candidate.is_some_and(|prior| prior != algo_id)
            || body.str_field("clientAlgoId")? != self.order.client.as_str()
            || body.str_field("algoType")? != "CONDITIONAL"
            || body.str_field("symbol")? != self.order.instrument.as_str()
            || body.str_field("side")? != self.order.side.as_str()
            || body.str_field("positionSide")? != terms.position_side.as_str()
            || body.bool_field("closePosition")? != terms.close_position()
            || body.str_field("orderType")? != approved.order_type
            || approved.time_in_force.as_deref().is_some_and(|tif| body.str_field("timeInForce") != Ok(tif))
            || (!terms.close_position() && (!terms.matches_position_intent(body, self.order.reduce_only)
                || Qty::parse(decimal(body, "quantity")?)? != self.order.qty))
            || (terms.priced && Price::parse(decimal(body, "price")?)? != self.order.price)
        {
            return Err(conflict("Binance algo order terms mismatch"));
        }
        if let Some(trigger) = approved.trigger_price {
            if Price::parse(decimal(body, "triggerPrice")?)? != trigger {
                return Err(invalid("Binance algo trigger price mismatch"));
            }
        }
        terms.check_echoes(body, false)?;
        let child = match body.get("actualOrderId") {
            None => None, // The POST ACK omits the child field.
            Some(Json::Str(value)) if value.is_empty() => None,
            Some(Json::Str(value)) => Some(value.parse::<i64>().map_err(|_| invalid("invalid Binance triggered order ID"))?),
            _ => return Err(invalid("invalid Binance triggered order ID")),
        };
        if child.is_some_and(|id| id <= 0) || self.native_id.is_some_and(|prior| Some(prior) != child)
            || self.child_candidate.is_some_and(|prior| Some(prior) != child) {
            return Err(conflict("Binance triggered order identity changed"));
        }
        Ok((algo_id, child))
    }

    // Seed only a new cancellation probe. None of these facts are trade
    // postings or a substitute for the signed child read.
    pub(super) fn bind_algo_cancel(&mut self, facts: myrmeon_core::cancel::CancelExecution) -> Result<()> {
        if !self.order.terms.algo || facts.terminal.is_some()
            || facts.close_activation.is_some_and(|qty| !self.order.terms.close_position()
                || !qty.is_positive() || qty <= facts.filled)
            || facts.working_price.is_some_and(|price| !price.is_positive()
                || self.order.terms.approved.price_match.is_none())
        {
            return Err(conflict("inconsistent USD-M cancel execution evidence"));
        }
        self.cumulative = facts.filled.to_qty()?;
        self.close_child_qty = facts.close_activation.map(Cash::to_qty).transpose()?;
        self.working_price = facts.working_price;
        self.trigger_seen = self.cumulative.is_positive()
            || self.close_child_qty.is_some() || self.working_price.is_some();
        Ok(())
    }

    pub(super) fn cancel_link(&mut self, scope: &Scope, body: &Json) -> Result<(i64, Option<i64>)> {
        // Use the same parent state transitions and execution constraints as
        // the monitor. A child identifier by itself is insufficient.
        self.algo_response(scope, body, &mut Vec::new(), true)?;
        if self.terminal || self.native_id.is_none() && (self.trigger_seen || self.execution.seen
            || body.str_field("algoStatus")? != "NEW" || body.str_field("actualOrderId")? != "")
        {
            return Err(conflict("unresolved USD-M cancellation target"));
        }
        Ok((self.algo_id.ok_or_else(|| invalid("missing USD-M cancel parent"))?, self.native_id))
    }

    pub fn effective_quantity(&self) -> Option<Qty> {
        if self.order.terms.close_position() { self.close_child_qty } else { Some(self.order.qty) }
    }

    pub(super) fn partial_spot_interrupted(&self, scope: &Scope) -> bool {
        self.unknown_reported && !self.terminal && self.cumulative.is_positive()
            && scope.product == Product::Spot && self.order.terms.list_kind().is_none()
            && self.order.terms.approved.quote_order_qty.is_none()
    }

    // A validated open status can restore an already identified order
    // after a transient read failure. Never infer settlement from an ACK.
    pub fn confirm_recovered_status(&mut self, scope: &Scope, reports: &mut Vec<VenueReport>) {
        // A single child status or matching zero totals cannot reopen the
        // parent. Verified booked partials have their own transition.
        if self.order.terms.list_kind().is_some() && (!self.signed_list_open || self.accounted.is_positive()) {
            return;
        }
        if self.partial_spot_interrupted(scope) {
            // A first execution observed after a zero-fill interruption is
            // itself the transition. Do not re-ack it on the following poll.
            if self.verified_spot_open() && reports.iter().any(|r| r.kind == Kind::PartiallyFilled) {
                self.unknown_reported = false;
            }
            return;
        }
        if !self.unknown_reported || self.terminal || self.needs_trade_page()
            || self.cumulative != self.accounted { return; }
        let mut ack = self.report(scope, Kind::Accepted, crate::jsonutil::now_ns(), "binance:reconciled-open");
        if ack.venue_order_id.is_empty() { return; }
        if !self.order.terms.priced { ack.price = Price::ZERO; }
        if !reports.iter().any(|r| r.kind == Kind::Accepted && r.venue_order_id == ack.venue_order_id) {
            reports.push(ack);
        }
        self.unknown_reported = false;
    }

    pub fn flush_confirmed_reports(&mut self, scope: &Scope, reports: &mut Vec<VenueReport>) {
        if let Some((ns, cumulative)) = self.awaiting_working_price_report {
            if self.accounted >= cumulative {
                // Settle executions covered by the lookup before repricing any
                // residual exposure under the same durable logical order.
                self.awaiting_working_price_report = None;
                let mut report = self.report(scope, Kind::Accepted, ns, "binance:query-working-price");
                report.price = self.working_price.unwrap_or(Price::ZERO);
                reports.push(report);
            }
        }
        if self.accounted == self.cumulative {
            reports.extend(self.deferred_terminal.take());
        }
    }

    fn fill_limit(&self) -> Option<Price> {
        self.working_price.or_else(|| self.order.terms.priced.then_some(self.order.price))
    }

    pub(super) fn verified_spot_open(&self) -> bool {
        self.signed_spot_open && !self.terminal && self.native_id.is_some()
            && self.order.terms.approved.quote_order_qty.is_none()
            && self.cumulative == self.accounted && self.cumulative < self.order.qty
            && !self.needs_trade_page()
    }

    /// The direct signed order and every native trade must agree. USD-M
    /// still requires the independent reverse row from the account watch.
    pub(super) fn verified_partial_fills(&self, scope: &Scope) -> Option<Vec<VenueReport>> {
        let standalone = match scope.product {
            Product::Spot => self.verified_spot_open(),
            Product::Perpetual => self.signed_usdm_open && !scope.perp_hedge_mode
                && self.order.terms.approved.order_type == "LIMIT" && !self.order.terms.algo
                && self.order.terms.approved.price_match.is_none() && self.algo_id.is_none(),
            _ => false,
        };
        if !standalone || self.terminal || self.native_id.is_none_or(|id| id <= 0)
            || self.terminal_status.is_some() || self.required_terminal.is_some()
            || !self.cumulative.is_positive() || self.accounted != self.cumulative
            || self.cumulative >= self.order.qty || self.needs_trade_page()
            || self.order.terms.list_kind().is_some() || self.list_id.is_some()
            || self.fills.values().any(|f| f.allocation || !f.native_time || f.completed_order)
        {
            return None;
        }
        Some(self.fills.values().map(|f| self.fill_report(scope, f)).collect())
    }

    pub(super) fn has_list_trade(&self, id: i64) -> bool {
        self.fills.contains_key(&(false, id))
    }

    pub(super) fn retry_list_history(&mut self) {
        if self.list_id.is_some() && !self.fills.is_empty() {
            self.trade_cursor = None;
            self.list_rescan = Some(0);
        }
    }

    // A signed total unchanged after interruption is insufficient. Merge
    // the ordered retry page against the known IDs of this child only.
    // validate_fills separately compares the economic facts and times.
    fn next_list_rescan(&self, start: i64, fills: &[Fill]) -> Result<Option<i64>> {
        let mut prior = self
            .fills
            .range((false, start)..=(false, i64::MAX))
            .map(|((_, id), _)| *id)
            .peekable();
        for fill in fills {
            if fill.id < start || prior.peek().is_some_and(|id| *id < fill.id) {
                return Err(invalid("missing Spot list execution in retry page"));
            }
            if prior.peek() == Some(&fill.id) {
                prior.next();
            }
        }
        if prior.next().is_none() {
            return Ok(None);
        }
        if fills.len() != 1000 {
            return Err(invalid("short Spot list retry history"));
        }
        Ok(fills.last().and_then(|fill| fill.id.checked_add(1)))
    }

    /// Only a resumed list needs to defer new rows until the last booked
    /// identity matches. Drain its existing native history one child page at
    /// a time. A placement timestamp cannot stand in for a signed trade.
    pub(super) fn list_trade_page(&self, scope: &Scope, after: Option<i64>) -> Vec<VenueReport> {
        use std::ops::Bound::{Excluded, Included};
        let start = after.map_or(Included((false, 0)), |id| Excluded((false, id)));
        self.fills
            .range((start, Included((false, i64::MAX))))
            .filter(|(_, fill)| fill.native_time)
            .take(1000)
            .map(|(_, fill)| {
                let mut report = self.report(
                    scope,
                    Kind::PartiallyFilled,
                    fill.ns,
                    "binance:myTrades:trade-time",
                );
                report.native_trade_id = Some(fill.id.to_string());
                report.qty = fill.qty;
                report.price = fill.price;
                report.fee = fill.fee;
                report.fee_asset = fill.asset.clone();
                report.gross_quote = fill.gross_quote;
                report
            })
            .collect()
    }

    pub fn complete(&self) -> bool {
        self.terminal && self.deferred_terminal.is_none() && self.awaiting_working_price_report.is_none()
            && !self.needs_trade_page()
    }

    /// Build the recovery witness from the same validated terminal facts used by the
    /// live monitor. The caller must have collected `reports` from this Tracker
    /// (including `flush_confirmed_reports`) before turning it into a witness.
    pub(super) fn terminal_witness(
        &self,
        scope: &Scope,
        reports: &[VenueReport],
    ) -> Result<Option<crate::venue::VenueTerminalWitness>> {
        if !self.terminal {
            return Ok(None);
        }
        let (kind, cumulative) = match self.terminal_status {
            Some((kind, cumulative)) => {
                if cumulative != self.cumulative {
                    return Err(invalid("Binance terminal cumulative changed"));
                }
                (kind, cumulative)
            }
            None => {
                // Spot order lists become terminal as one logical order without
                // setting Tracker::terminal_status. Their emitted terminal-kind
                // report is authoritative and tracked.cumulative is the sum of
                // all completed legs.
                let kind = reports
                    .iter()
                    .rev()
                    .find(|report| report.kind.is_terminal())
                    .map(|report| report.kind)
                    .ok_or_else(|| invalid("Binance completed order has no terminal report"))?;
                (kind, self.cumulative)
            }
        };
        let report = match kind {
            Kind::Filled => reports.iter().rev().find(|report| {
                report.kind == Kind::Filled && report.native_trade_id.is_some()
            }),
            Kind::Canceled | Kind::Expired | Kind::Rejected => reports
                .iter()
                .rev()
                .find(|report| report.kind == kind),
            _ => None,
        }.cloned().ok_or_else(|| invalid("Binance completed order has no terminal witness report"))?;
        if report.instrument != self.order.instrument
            || report.client_order_id != self.order.client.as_str()
            || report.venue != scope.venue
            || report.account != scope.account
        {
            return Err(invalid("Binance terminal witness scope mismatch"));
        }
        let valid = match kind {
            Kind::Filled => cumulative.is_positive() && report.qty <= cumulative,
            Kind::Canceled | Kind::Expired => report.qty == cumulative,
            Kind::Rejected => cumulative.is_zero() && report.qty.is_zero(),
            _ => false,
        };
        if !valid {
            return Err(invalid("Binance terminal witness conflicts with its cumulative fills"));
        }
        Ok(Some(crate::venue::VenueTerminalWitness {
            report,
            cumulative_qty: cumulative,
            product: scope.product,
        }))
    }

    pub fn needs_trade_page(&self) -> bool {
        // On a quote-sized market order, the final base quantity becomes known
        // only with the terminal execution state.
        if self.order.terms.approved.quote_order_qty.is_some() && !self.terminal {
            return false;
        }
        self.accounted < self.cumulative || self.missing_trade_times > 0 || self.list_rescan.is_some()
    }

    pub fn report(&self, scope: &Scope, kind: Kind, ns: i64, provenance: &str) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: scope.venue.clone(),
            account: scope.account.clone(),
            instrument: self.order.instrument.clone(),
            venue_order_id: if let Some(kind) = self.order.terms.list_kind() {
                self.list_id.map(|id| format!("{}:{id}", kind.tag()))
            } else {
                self.algo_id.map(|id| format!("algo:{id}")).or_else(|| self.native_id.map(|id| id.to_string()))
            }.unwrap_or_default(),
            client_order_id: self.order.client.as_str().into(),
            native_trade_id: None,
            kind,
            qty: Qty::ZERO,
            price: self.order.price,
            fee: Cash::ZERO,
            fee_asset: scope.quote.clone(),
            time: LogicalTime::new(scope.timeline.clone(), ns),
            provenance: provenance.into(),
        }
    }

    pub fn order_response(
        &mut self,
        scope: &Scope,
        body: &Json,
        reports: &mut Vec<VenueReport>,
    ) -> Result<()> {
        if self.order.terms.algo {
            self.algo_response(scope, body, reports, false)
        } else if self.order.terms.list_kind().is_some() {
            super::order_list::observe_list(self, scope, body, false, reports)
        } else {
            self.order_state(scope, body, reports, false)
        }
    }

    pub fn order_query_response(
        &mut self,
        scope: &Scope,
        body: &Json,
        reports: &mut Vec<VenueReport>,
    ) -> Result<()> {
        self.order_state(scope, body, reports, true)
    }

    fn order_state(
        &mut self,
        scope: &Scope,
        body: &Json,
        reports: &mut Vec<VenueReport>,
        signed_lookup: bool,
    ) -> Result<()> {
        let client = body.str_field("clientOrderId")?;
        let terms = &self.order.terms;
        let approved = &terms.approved;
        // The signed algo lookup establishes the matching engine child by ID.
        // Binance generates its client ID independently of the parent clientAlgoId.
        let child = signed_lookup && terms.algo && self.native_id.is_some();
        let canceled_spot = signed_lookup
            && scope.product == Product::Spot
            && body.str_field("status").ok() == Some("CANCELED")
            && client == super::spot_cancel_id(&self.order.client);
        let standalone_spot = signed_lookup && scope.product == Product::Spot && self.list_id.is_none();
        let canceled_list_leg = signed_lookup && self.list_id.is_some()
            && matches!(body.str_field("status"), Ok("CANCELED" | "EXCHANGE_CANCELED" | "EXPIRED"));
        if body.str_field("symbol")? != self.order.instrument.as_str()
            || (client != self.order.client.as_str() && !canceled_spot && !child && !canceled_list_leg)
        {
            return Err(conflict("Binance order response identity mismatch"));
        }
        let order_id = id(body, "orderId")?;
        if standalone_spot && order_id == 0 {
            return Err(invalid("missing Binance Spot order identity"));
        }
        if self.native_id.is_some_and(|v| v != order_id)
            || !terms.algo && self.rejection_candidate.is_some_and(|prior| prior != order_id) {
            return Err(conflict("Binance native order identity changed"));
        }
        // Preserve constraints as soon as the original identity matches.
        // Later checks may fail or take the price-match ACK shortcut. Neither
        // an incomplete denial nor a contradictory fill grants an ACK or GET key.
        if order_id > 0 && body.get("status").and_then(Json::as_str) == Some("REJECTED") {
            if !terms.algo && self.list_id.is_none() && terms.list_kind().is_none()
                && client == self.order.client.as_str()
            {
                self.rejection_candidate.get_or_insert(order_id);
                self.execution.observe(body);
            } else if child {
                self.execution.observe(body);
            }
        }
        if self.list_id.is_some_and(|id| body.int_field("orderListId") != Ok(id)) {
            return Err(conflict("Binance child order is outside the approved OCO list"));
        }
        if standalone_spot && body.get("orderListId").is_some() && body.int_field("orderListId")? != -1 {
            return Err(conflict("Binance standalone order is a list leg"));
        }
        if standalone_spot && body.get("origClientOrderId").is_some()
            && body.str_field("origClientOrderId")? != self.order.client.as_str() {
            return Err(conflict("Binance original order identity mismatch"));
        }
        let ns = time_ns(
            body.get("transactTime")
                .or_else(|| body.get("updateTime"))
                .or_else(|| body.get("time"))
                .and_then(Json::as_i64)
                .ok_or_else(|| invalid("missing native order time"))?,
        )?;
        let price_matched = scope.product == Product::Perpetual && approved.price_match.is_some();
        if price_matched && !signed_lookup {
            if body.get("status").and_then(Json::as_str) == Some("REJECTED") {
                return Err(invalid("price-match rejection requires a signed lookup"));
            }
            // A placement response establishes identity only. A signed order lookup
            // must establish the working price before any execution is accounted.
            self.accept(scope, order_id, ns, true, reports);
            return Ok(());
        }
        let status = body
            .get("status")
            .map(|_| body.str_field("status"))
            .transpose()?;
        if signed_lookup && status.is_none() {
            return Err(invalid("signed order lookup missing status"));
        }
        if let Some(status) = status {
            let quote_sized = approved.quote_order_qty.is_some();
            let cumulative = Qty::parse(decimal(body, "executedQty")?)?;
            if cumulative.is_zero() && self.execution.seen {
                return Err(conflict("Binance zero cumulative conflicts with prior execution evidence"));
            }
            let required_quote = self.execution.check(scope, body, signed_lookup, cumulative)?;
            let close_child = child && terms.close_position();
            let working_price = if price_matched && status != "REJECTED" {
                let price = Price::parse(decimal(body, "price")?)?;
                if price.is_positive() {
                    if self.working_price.is_some_and(|prior| prior != price) {
                        return Err(invalid("USD-M working price changed"));
                    }
                    Some(price)
                } else if cumulative == Qty::ZERO && self.working_price.is_none()
                    && matches!(status, "CANCELED" | "EXPIRED" | "EXPIRED_IN_MATCH") {
                    None
                } else {
                    return Err(invalid("unconfirmed USD-M working price"));
                }
            } else {
                None
            };
            let requested = if close_child {
                let actual = Qty::parse(decimal(body, "origQty")?)?;
                if self.close_child_qty.is_some_and(|prior| prior != actual) {
                    return Err(invalid("Binance close child quantity changed"));
                }
                actual
            } else {
                self.order.qty
            };
            let expected_type = if child {
                if terms.limit_type { "LIMIT" } else { "MARKET" }
            } else {
                approved.order_type.as_str()
            };
            if body.str_field("side")? != self.order.side.as_str()
                || body.str_field("type")? != expected_type
                || approved.time_in_force.as_deref().is_some_and(|tif| body.str_field("timeInForce") != Ok(tif))
                || (!quote_sized && !close_child && Qty::parse(decimal(body, "origQty")?)? != requested)
                || (terms.priced && Price::parse(decimal(body, "price")?)? != self.order.price)
            {
                return Err(conflict("Binance order response terms mismatch"));
            }
            if let Some(principal) = approved.quote_order_qty {
                if Cash::parse(decimal(body, "origQuoteOrderQty")?)? != principal {
                    return Err(conflict("Binance market quote principal mismatch"));
                }
            }
            if scope.product == Product::Spot {
                if let Some(trigger) = approved.trigger_price {
                    if (signed_lookup || body.get("stopPrice").is_some())
                        && Price::parse(decimal(body, "stopPrice")?)? != trigger
                    {
                        return Err(conflict("Binance Spot trigger price mismatch"));
                    }
                }
            }
            if !child {
                terms.check_echoes(body, scope.product == Product::Spot)?;
            }
            if scope.product == Product::Perpetual {
                let position = body.str_field("positionSide")?;
                if position != terms.position_side.as_str() || (!close_child && !terms.matches_position_intent(body, self.order.reduce_only)) {
                    return Err(conflict("USD-M position intent mismatch"));
                }
            }
            if status == "REJECTED" {
                self.verify_rejection(scope, body, order_id, signed_lookup)?;
            }
            let terminal = match status {
                "NEW" | "PENDING_NEW" if cumulative == Qty::ZERO => None,
                "PARTIALLY_FILLED" if cumulative.is_positive() && (quote_sized || cumulative < requested) => {
                    None
                }
                "FILLED" if cumulative.is_positive() && (quote_sized || cumulative == requested) => Some(Kind::Filled),
                "PENDING_CANCEL" => None,
                "EXPIRED" | "EXPIRED_IN_MATCH" => Some(Kind::Expired),
                "CANCELED" | "EXCHANGE_CANCELED" => Some(Kind::Canceled),
                "REJECTED" if cumulative == Qty::ZERO => Some(Kind::Rejected),
                "NEW" | "PENDING_NEW" | "PARTIALLY_FILLED" | "FILLED" | "REJECTED" => {
                    return Err(conflict("Binance order status contradicts execution quantity"));
                }
                _ => return Err(invalid("unsupported native order status")),
            };
            if cumulative < self.cumulative
                || (!quote_sized && cumulative > requested)
                || self
                    .terminal_status.or(self.required_terminal)
                    .is_some_and(|seen| Some(seen) != terminal.map(|k| (k, cumulative)))
            {
                return Err(conflict("inconsistent cumulative or terminal native state"));
            }
            let fills = match body.get("fills") {
                Some(Json::Array(_)) if quote_sized || approved.sor == Some(true) => Vec::new(),
                Some(Json::Array(rows)) if scope.product == Product::Spot => rows
                    .iter()
                    .map(|r| Fill::parse(r, "tradeId", ns, &self.order, self.fill_limit()))
                    .collect::<Result<Vec<_>>>()?,
                None => Vec::new(),
                _ => return Err(invalid("invalid Binance fills array")),
            };
            let accounted_quote = self.validate_fills(&fills, cumulative, required_quote)?;
            self.accept(scope, order_id, ns, terminal != Some(Kind::Rejected), reports);
            if self.working_price.is_none() && working_price.is_some() {
                self.working_price = working_price;
                self.awaiting_working_price_report = Some((ns, cumulative));
            }
            if close_child && self.close_child_qty.is_none() {
                self.close_child_qty = Some(requested);
                let mut report = self.report(scope, Kind::Accepted, ns, "binance:close-child");
                report.price = Price::ZERO;
                report.qty = requested;
                reports.push(report);
            }
            self.cumulative = cumulative;
            self.execution.retain_signed(cumulative, required_quote);
            self.required_quote = required_quote;
            self.accounted_quote = accounted_quote;
            self.install(scope, fills, reports)?;
            // A local standalone order cannot establish remote list membership.
            // A signed OPEN requires the venue's explicit standalone sentinel.
            self.signed_spot_open = standalone_spot && body.int_field("orderListId") == Ok(-1)
                && matches!(status, "NEW" | "PARTIALLY_FILLED");
            if signed_lookup && (child || self.list_id.is_some()) {
                self.signed_child_client = Some(client.to_owned());
            }
            self.signed_usdm_open = signed_lookup && scope.product == Product::Perpetual
                && matches!(status, "NEW" | "PARTIALLY_FILLED");
            self.signed_list_open = signed_lookup && self.list_id.is_some()
                && matches!(status, "NEW" | "PARTIALLY_FILLED");
            if let Some(kind) = terminal {
                if self.terminal_status.is_none() && kind != Kind::Filled {
                    let mut report = self.report(scope, kind, ns, "binance:order");
                    if kind == Kind::Rejected {
                        if signed_lookup {
                            report.provenance = myrmeon_core::oms::BINANCE_VERIFIED_ZERO_REJECTION.into();
                            report.time = LogicalTime::new(scope.timeline.clone(), time_ns(body.int_field("updateTime")?)?);
                            report.price = Price::ZERO;
                        } else {
                            report.provenance = status_rejection(scope.product, body);
                        }
                    }
                    report.qty = cumulative;
                    if (close_child || price_matched || self.execution.constrained()) && self.accounted < cumulative {
                        self.deferred_terminal = Some(report);
                    } else {
                        reports.push(report);
                    }
                }
                self.terminal = true;
                self.terminal_status = Some((kind, cumulative));
            }
        } else {
            // An ACK establishes identity. It says nothing about cumulative or fills.
            self.accept(scope, order_id, ns, true, reports);
        }
        Ok(())
    }

    fn accept(
        &mut self,
        scope: &Scope,
        id: i64,
        ns: i64,
        emit: bool,
        reports: &mut Vec<VenueReport>,
    ) {
        let first = self.native_id.is_none();
        self.native_id = Some(id);
        if first && emit {
            let mut report = self.report(scope, Kind::Accepted, ns, "binance:order");
            if scope.product == Product::Perpetual && !self.order.terms.priced {
                report.price = Price::ZERO;
            }
            reports.push(report);
        }
    }

    fn validate_fills(&self, fills: &[Fill], cumulative: Qty, required_quote: Option<Cash>) -> Result<Cash> {
        let mut page = BTreeMap::new();
        let mut qty = self.accounted;
        for fill in fills {
            let key = (fill.allocation, fill.id);
            if let Some(prior) = self
                .fills
                .get(&key)
                .or_else(|| page.get(&key).copied())
            {
                if !fill.same_trade(prior) {
                    return Err(conflict("conflicting Binance trade identity"));
                }
            } else {
                qty = qty.checked_add(fill.qty)?;
                page.insert(key, fill);
            }
        }
        if qty > cumulative {
            return Err(conflict("trades exceed native cumulative execution"));
        }
        let mut quote = self.accounted_quote;
        if let Some(expected) = required_quote {
            // Include any previously booked history once when the guard
            // first activates. Subsequent pages only add new identities.
            let prior = self.required_quote.is_none().then(|| self.fills.values());
            for fill in prior.into_iter().flatten().chain(page.values().copied()) {
                let payment = fill.gross_quote.ok_or_else(|| invalid("Binance trade quote unavailable"))?;
                quote = quote.checked_add(payment)?;
            }
            // Every remaining native trade must have a positive payment.
            if quote > expected || (quote == expected) != (qty == cumulative) {
                return Err(conflict("Binance trade quotes disagree with the signed order total"));
            }
        }
        Ok(quote)
    }

    fn reports_payment(&self, scope: &Scope) -> bool {
        scope.product == Product::Spot && (scope.live || self.order.terms.approved.quote_order_qty.is_some()
            || self.order.terms.approved.sor == Some(true))
    }

    fn fill_report(&self, scope: &Scope, fill: &Fill) -> VenueReport {
        let kind = if fill.completed_order { Kind::Filled } else { Kind::PartiallyFilled };
        let provenance = match (fill.native_time, scope.product) {
            (true, Product::Spot) if fill.allocation => "binance:myAllocations:allocation-time",
            (false, _) => "binance:spot-full:order-transact-time",
            (true, Product::Spot) => "binance:myTrades:trade-time",
            (true, Product::Perpetual) => "binance:userTrades:trade-time",
            (true, Product::PredictionClaim) => unreachable!("not a Binance product"),
        };
        let mut r = self.report(scope, kind, fill.ns, provenance);
        // USD-M and fixed controlled Spot can need a native quote as a
        // cross-check without changing their economic report schema.
        if self.reports_payment(scope) { r.gross_quote = fill.gross_quote; }
        r.native_trade_id = Some(if fill.allocation { format!("sor:{}", fill.id) } else { fill.id.to_string() });
        r.price = fill.price;
        r.qty = fill.qty;
        r.fee = fill.fee;
        r.fee_asset = fill.asset.clone();
        r
    }

    fn install(
        &mut self,
        scope: &Scope,
        fills: Vec<Fill>,
        reports: &mut Vec<VenueReport>,
    ) -> Result<()> {
        for mut fill in fills {
            let key = (fill.allocation, fill.id);
            if let Some(stored) = self.fills.get(&key) {
                if stored.native_time || !fill.native_time { continue; }
                // Same economic fact. Upgrade only the timestamp evidence. The Core
                // receives the same scoped trade identity and original fill kind.
                fill.completed_order = stored.completed_order;
                self.missing_trade_times -= 1;
            } else {
                self.accounted = self.accounted.checked_add(fill.qty)?;
                fill.completed_order = if self.order.terms.approved.quote_order_qty.is_some() {
                    self.terminal_status == Some((Kind::Filled, self.accounted))
                } else {
                    self.effective_quantity() == Some(self.accounted)
                };
                if !fill.native_time { self.missing_trade_times += 1; }
            }
            if fill.native_time && scope.product == Product::PredictionClaim {
                return Err(invalid("unsupported Binance product"));
            }
            reports.push(self.fill_report(scope, &fill));
            self.fills.insert(key, fill);
        }
        Ok(())
    }

    pub fn trade_page(
        &mut self, scope: &Scope, body: &Json, reports: &mut Vec<VenueReport>,
    ) -> Result<Option<i64>> {
        self.fill_page(scope, body, reports, false)
    }

    pub fn allocation_page(
        &mut self, scope: &Scope, body: &Json, reports: &mut Vec<VenueReport>,
    ) -> Result<Option<i64>> {
        self.fill_page(scope, body, reports, true)
    }

    fn fill_page(
        &mut self, scope: &Scope, body: &Json, reports: &mut Vec<VenueReport>, allocation: bool,
    ) -> Result<Option<i64>> {
        let order_id = self
            .native_id
            .ok_or_else(|| invalid("missing native order identity"))?;
        let rows = body
            .as_array()
            .ok_or_else(|| invalid("invalid Binance trade page"))?;
        let mut fills = Vec::with_capacity(rows.len());
        let mut last_id = None;
        for row in rows {
            if allocation && (row.str_field("allocationType")? != "SOR" || row.bool_field("isAllocator")?) {
                return Err(invalid("Binance allocation is not a trade for the submitted order"));
            }
            let correct_side = match scope.product {
                Product::PredictionClaim => return Err(invalid("unsupported Binance product")),
                Product::Spot => row.bool_field("isBuyer")? == (self.order.side == Side::Buy),
                Product::Perpetual => {
                    row.str_field("side")? == self.order.side.as_str()
                        && row.str_field("positionSide")? == self.order.terms.position_side.as_str()
                }
            };
            if !correct_side
                || row.str_field("symbol")? != self.order.instrument.as_str()
                || id(row, "orderId")? != order_id
            {
                return Err(conflict("Binance trade does not match order scope"));
            }
            let key = if allocation { "allocationId" } else { "id" };
            let mut fill = Fill::parse(row, key, time_ns(row.int_field("time")?)?, &self.order, self.fill_limit())?;
            if self.required_quote.is_some() || self.reports_payment(scope) {
                let amount = if self.required_quote.is_some() {
                    rejection::amount(row, "quoteQty")?
                } else {
                    Cash::parse(decimal(row, "quoteQty")?)?
                };
                if !amount.is_positive() { return Err(invalid("Binance trade has no positive quote consideration")); }
                fill.gross_quote = Some(amount);
            } else if self.list_id.is_none() && row.get("quoteQty").is_some() {
                // A future denial may require proving this earlier payment.
                // Keep supplied native data even when the report omits it.
                fill.gross_quote = rejection::amount(row, "quoteQty").ok().filter(|q| q.is_positive());
            }
            if last_id.is_some_and(|last| last > fill.id) {
                return Err(invalid("unordered Binance trade page"));
            }
            last_id = Some(fill.id);
            fills.push(fill);
        }
        let accounted_quote = self.validate_fills(&fills, self.cumulative, self.required_quote)?;
        let rescan = match self.list_rescan {
            Some(start) => self.next_list_rescan(start, &fills)?,
            None => None,
        };
        self.install(scope, fills, reports)?;
        self.accounted_quote = accounted_quote;
        self.list_rescan = rescan;
        if rows.len() == 1000 {
            Ok(last_id.and_then(|id| id.checked_add(1)))
        } else {
            Ok(None)
        }
    }
}
