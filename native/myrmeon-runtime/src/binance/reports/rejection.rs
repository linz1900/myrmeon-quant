//! A rejection is evidence about the original order, never about one leg.
use super::*;

fn zero(value: &Json) -> bool {
    value.as_str().is_some_and(|s| {
        s == "0"
            || s.strip_prefix("0.")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b == b'0'))
    })
}

const QUOTE_TOTALS: [&str; 3] = ["cumQuote", "cummulativeQuoteQty", "cumulativeQuoteQty"];

/// External execution amounts are unsigned decimal strings. Do not round a
/// fractional unit away, turn malformed input into zero or invent a total.
pub(super) fn amount(body: &Json, key: &str) -> Result<Cash> {
    let raw = body.str_field(key)?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !raw.split_once('.').map_or_else(|| digits(raw), |(a, b)| digits(a) && digits(b)) {
        return Err(invalid("invalid Binance execution amount"));
    }
    let value = Cash::parse(decimal(body, key)?)?;
    if value.is_zero() && !body.get(key).is_some_and(zero) {
        return Err(invalid("ambiguous Binance execution zero"));
    }
    Ok(value)
}

/// A denial may constrain a later observation. It cannot book a fill, bind
/// an order or set a terminal. A second denial cannot reduce either minimum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ExecutionBounds {
    pub(super) seen: bool,
    quantity: Qty,
    quote: Cash,
    ambiguous: bool,
}

impl ExecutionBounds {
    pub(super) fn merge(&mut self, prior: Self) {
        self.seen |= prior.seen;
        self.quantity = self.quantity.max(prior.quantity);
        self.quote = self.quote.max(prior.quote);
        self.ambiguous |= prior.ambiguous;
    }

    pub(super) fn observe(&mut self, body: &Json) {
        let mut row = Self::default();
        for key in ["executedQty", "cumQty"] {
            if body.get(key).is_some() {
                match amount(body, key).and_then(Cash::to_qty) {
                    Ok(qty) => row.quantity = row.quantity.max(qty),
                    Err(_) => row.ambiguous = true,
                }
            }
        }
        for key in QUOTE_TOTALS {
            if body.get(key).is_some() {
                match amount(body, key) {
                    Ok(quote) => row.quote = row.quote.max(quote),
                    Err(_) => row.ambiguous = true,
                }
            }
        }
        // A price alone supplies no quantity. A denial's embedded fills
        // cannot be reconciled by comparing aggregate quantities alone.
        row.ambiguous |= body.get("avgPrice").is_some_and(|v| !zero(v))
            && (amount(body, "avgPrice").is_err() || row.quantity.is_zero() && row.quote.is_zero())
            || body.get("fills").is_some_and(|v| v.as_array().is_none_or(|rows| !rows.is_empty()));
        row.seen = row.constrained();
        self.merge(row);
    }

    pub(super) fn constrained(self) -> bool {
        self.ambiguous || self.quantity.is_positive() || self.quote.is_positive()
    }

    // A higher signed total remains a minimum if its trade scan fails and
    // the monitor must rebuild. Never advance accounted fills from a GET.
    pub(super) fn retain_signed(&mut self, qty: Qty, quote: Option<Cash>) {
        if self.constrained() {
            self.quantity = self.quantity.max(qty);
            if let Some(total) = quote {
                self.quote = self.quote.max(total);
            }
        }
    }

    /// For a prior quote claim require the native quote total and reconcile
    /// it against unique signed trade rows before the terminal can escape.
    pub(super) fn check(self, scope: &Scope, body: &Json, signed: bool, qty: Qty) -> Result<Option<Cash>> {
        if !self.constrained() {
            return Ok(None);
        }
        if self.ambiguous || !signed || qty < self.quantity || qty.is_zero()
            || amount(body, "executedQty")?.to_qty()? != qty
            || body.get("cumQty").is_some() && amount(body, "cumQty")?.to_qty()? != qty
            || body.get("fills").is_some_and(|v| v.as_array().is_none_or(|rows| !rows.is_empty()))
        {
            return Err(conflict("Binance order cannot resolve contrary rejection evidence"));
        }
        if self.quote.is_zero() {
            return Ok(None);
        }
        let key = if scope.product == Product::Spot { "cummulativeQuoteQty" } else { "cumQuote" };
        let quote = amount(body, key)?;
        if quote < self.quote || QUOTE_TOTALS.iter().any(|k| body.get(k).is_some() && amount(body, k) != Ok(quote)) {
            return Err(conflict("Binance quote total conflicts with prior execution evidence"));
        }
        Ok(Some(quote))
    }
}

impl Tracker {
    /// Preserve a qualified parent and any exposed child before interpreting
    /// its status. Only a valid link can route a later child query.
    pub(super) fn note_trigger(&mut self, body: &Json, algo: i64, child: Option<i64>) {
        let status = body.get("algoStatus").and_then(Json::as_str);
        if let Some(id) = child {
            self.child_candidate.get_or_insert(id);
        }
        self.trigger_seen |= child.is_some()
            || matches!(status, Some("TRIGGERING" | "TRIGGERED" | "FINISHED"))
            || body.get("triggerTime").is_some_and(|t| t.as_i64() != Some(0))
            || body.get("actualPrice").is_some_and(|p| !zero(p));
        self.execution.observe(body);
        if self.trigger_seen || self.execution.seen || status == Some("REJECTED") {
            self.rejection_candidate.get_or_insert(algo);
        }
    }

    /// Called after normal product, identity and approved term checks and
    /// before installing an ID, terminal status or economic report.
    pub(super) fn verify_rejection(
        &self,
        scope: &Scope,
        body: &Json,
        native: i64,
        signed: bool,
    ) -> Result<()> {
        let unresolved = || invalid("incomplete Binance original rejection evidence");
        let contrary = || conflict("Binance rejection conflicts with order or execution evidence");
        let terms = &self.order.terms;
        let approved = &terms.approved;
        let spot = scope.product == Product::Spot;
        let parent = terms.algo;
        if native <= 0
            || scope.venue.as_str() != "binance"
            || !scope.includes(&self.order.instrument)
            || terms.list_kind().is_some()
            || self.list_id.is_some()
            || !self.children.is_empty()
            || self.rejection_blocked
            || self.execution.seen
            || self.trigger_seen
            || self.child_candidate.is_some()
            || self.close_child_qty.is_some()
            || self.cumulative != Qty::ZERO
            || self.accounted != Qty::ZERO
            || !self.fills.is_empty()
            || self.missing_trade_times != 0
            || self.deferred_terminal.is_some()
            || self.awaiting_working_price_report.is_some()
            || self
                .terminal_status
                .is_some_and(|s| s != (Kind::Rejected, Qty::ZERO))
            || parent && (spot || !signed || self.native_id.is_some())
            || !parent && self.algo_id.is_some()
        {
            return Err(contrary());
        }
        if signed {
            let at = body.int_field("updateTime")?;
            if at <= 0 || time_ns(at).is_err() {
                return Err(unresolved());
            }
        }
        // The common order parser already checked the echoed values. A
        // refusal also needs each approved option to be present, even when
        // an ordinary open-order response could omit that optional echo.
        for (name, _) in &terms.fields {
            let key = match *name {
                "type" if parent => "orderType",
                "quoteOrderQty" => "origQuoteOrderQty",
                key => key,
            };
            if body.get(key).is_none() {
                return Err(unresolved());
            }
        }
        if !terms.priced && !body.get("price").is_some_and(zero)
            || terms.close_position() && !body.get("quantity").is_some_and(zero)
            || approved.quote_order_qty.is_some() && !body.get("origQty").is_some_and(zero)
        {
            return Err(contrary());
        }
        if !spot {
            terms.validate_position_mode(scope.perp_hedge_mode, self.order.side, self.order.reduce_only)?;
        }
        if parent {
            // Query Algo Order does not expose a child cumulative. Only a
            // matching untriggered parent with all three negative witnesses
            // can exclude a child. Positive trigger times need separate proof.
            if body.str_field("algoStatus")? != "REJECTED"
                || body.str_field("actualOrderId")? != ""
                || body.int_field("triggerTime")? != 0
                || !body.get("actualPrice").is_some_and(zero)
            {
                return Err(unresolved());
            }
        } else {
            let quote = if spot { "cummulativeQuoteQty" } else { "cumQuote" };
            if !body.get("executedQty").is_some_and(zero)
                || !body.get(quote).is_some_and(zero)
                || spot && body.int_field("orderListId") != Ok(-1)
            {
                return Err(unresolved());
            }
        }
        // Unknown aliases and nested payloads cannot be used as negative
        // evidence. Keep the original and conditional schemas disjoint.
        for (key, value) in body.as_object().ok_or_else(unresolved)? {
            let valid = match key.as_str() {
                "symbol" | "side" | "price" => true,
                "timeInForce" => {
                    value.as_str() == approved.time_in_force.as_deref() && value.as_str().is_some()
                }
                "updateTime" | "transactTime" | "time" | "createTime" => {
                    value.as_i64().is_some_and(|n| n > 0 && time_ns(n).is_ok())
                }
                "status" | "orderId" | "clientOrderId" | "type" | "origQty" => !parent,
                "code" | "msg" => !signed && !parent,
                "origClientOrderId" => spot && value.as_str() == Some(self.order.client.as_str()),
                "orderListId" => spot && value.as_i64() == Some(-1),
                "executedQty" => zero(value),
                "fills" => value.as_array().is_some_and(|rows| rows.is_empty()),
                "cummulativeQuoteQty" => spot && zero(value),
                "origQuoteOrderQty" => spot && (approved.quote_order_qty.is_some() || zero(value)),
                "isWorking" => spot && value.as_bool() == Some(false),
                "workingTime" => spot && value.as_i64().is_some_and(|t| t <= 0),
                "icebergQty" => spot && (approved.iceberg_qty.is_some() || zero(value)),
                "stopPrice" => !parent && (approved.trigger_price.is_some() || zero(value)),
                "trailingDelta" => spot && approved.trailing_delta.is_some(),
                "pegPriceType" | "pegOffsetType" | "pegOffsetValue" => {
                    spot && approved.peg_price_type.is_some()
                }
                "quoteNotionalLimit" => spot && approved.quote_notional_limit.is_some(),
                "strategyId" => {
                    spot && approved.strategy_id.is_some() && value.as_i64() == approved.strategy_id
                }
                "strategyType" => {
                    spot && approved.strategy_type.is_some() && value.as_i64() == approved.strategy_type
                }
                "selfTradePreventionMode" => value.as_str().is_some_and(|s| !s.is_empty()),
                "positionSide" => !spot,
                "origType" => !spot && !parent && value.as_str() == Some(&approved.order_type),
                "avgPrice" | "cumQty" | "cumQuote" => !spot && zero(value),
                "reduceOnly" => {
                    !spot
                        && value.as_bool()
                            == Some(
                                !terms.close_position() && !scope.perp_hedge_mode && self.order.reduce_only,
                            )
                }
                "closePosition" => !spot && value.as_bool() == Some(terms.close_position()),
                "priceMatch" => {
                    !spot && value.as_str() == Some(approved.price_match.as_deref().unwrap_or("NONE"))
                }
                "priceProtect" => !spot && value.as_bool() == Some(approved.price_protect.unwrap_or(false)),
                "goodTillDate" => !spot && value.as_i64() == Some(approved.good_till_date.unwrap_or(0)),
                "workingType" => {
                    !spot
                        && value.as_str().is_some_and(|s| !s.is_empty())
                        && (!parent || approved.working_type.is_some())
                }
                "algoId" | "clientAlgoId" | "algoType" | "orderType" | "quantity" | "algoStatus"
                | "actualOrderId" | "actualPrice" | "triggerTime" => parent,
                "triggerPrice" => parent && (approved.trigger_price.is_some() || zero(value)),
                "activatePrice" => parent && approved.activation_price.is_some(),
                "callbackRate" => parent && approved.callback_rate.is_some(),
                _ => false,
            };
            if !valid {
                return Err(contrary());
            }
        }
        Ok(())
    }
}
