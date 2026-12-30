//! Account-scoped reverse inventory for the closed Spot fixture. This reader
//! supports one standalone, unfilled BUY and a complete, stable account cut.
//! No execution owner or authority can be derived from the optional client ID.
use super::*;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "incomplete or conflicting external Spot order evidence",
    }
}

fn positive(row: &Json, field: &str) -> Result<i64> {
    row.int_field(field)
        .and_then(|n| if n > 0 { Ok(n) } else { Err(invalid()) })
}

struct Observation {
    key: Digest,
    payload: Json,
    quote_total: Cash,
}

pub(super) fn bind_envelope(
    payload: Json,
    generation: u64,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Json {
    payload
        .set("auth_generation", Json::int(generation as i64))
        .set("timeline", Json::str(logical.timeline_id.as_str()))
        .set("logical_ns", Json::int(logical.ticks_ns))
        .set("boot_namespace", Json::str(&mono.boot_namespace))
        .set("mono_ns", Json::int(mono.ticks_ns))
}

impl EconomicCore {
    pub fn external_order_obligations(&self) -> impl ExactSizeIterator<Item = &Json> {
        let rows: &[Json] =
            if let Some(inventory) = self.account_observations.spot_inventory.as_deref() {
                inventory.obligations()
            } else {
                self.account_observations
                    .external_orders
                    .values()
                    .next()
                    .map_or(&[], |event| std::slice::from_ref(&event.payload))
            };
        rows.iter()
    }

    fn external_spot_observation(&self, evidence: &Json) -> Result<Observation> {
        let scope = &self.config.descriptor;
        let range = self.client_range_head().ok_or_else(invalid)?;
        evidence.config_fields(
            "controlled Spot inventory",
            &[
                "schema",
                "account",
                "native_account_uid",
                "venue",
                "product",
                "wallet",
                "orders",
            ],
        )?;
        let uid = positive(evidence, "native_account_uid")?;
        let wallet = evidence.get("wallet").ok_or_else(invalid)?;
        let orders = evidence
            .get("orders")
            .and_then(Json::as_array)
            .ok_or_else(invalid)?;
        let [order] = orders.as_slice() else {
            return Err(invalid());
        };
        let cut = positive(wallet, "updateTime")?;
        if scope.mode != Mode::LiveControlled
            || scope.product != Product::Spot
            || scope.venue.as_str() != "binance"
            || scope.spot_fees != SpotFeePolicy::Quote
            || evidence.str_field("schema")? != "myrmeon-controlled-spot-inventory/1"
            || evidence.str_field("venue")? != scope.venue.as_str()
            || evidence.str_field("product")? != scope.product.as_str()
            || evidence.str_field("account")? != scope.account.as_str()
            || positive(wallet, "uid")? != uid
            || wallet.str_field("accountType")? != "SPOT"
            || wallet.int_field("openOrderCount")? != 1
            || !wallet.bool_field("openOrdersComplete")?
            || wallet.get("nextCursor") != Some(&Json::Null)
        {
            return Err(invalid());
        }

        order.config_fields(
            "standalone Spot order",
            &[
                "symbol",
                "clientOrderId",
                "orderId",
                "origQty",
                "executedQty",
                "price",
                "side",
                "type",
                "timeInForce",
                "status",
                "orderListId",
                "updateTime",
            ],
        )?;
        let instrument = InstrumentId::new(order.str_field("symbol")?)?;
        let native = positive(order, "orderId")?.to_string();
        let observed = positive(order, "updateTime")?;
        let alias = order.config_str("clientOrderId")?;
        let qty = Qty::parse(order.str_field("origQty")?)?;
        let price = Price::parse(order.str_field("price")?)?;
        if instrument != scope.instrument
            || observed > cut
            || order.int_field("orderListId")? != -1
            || order.str_field("side")? != "BUY"
            || order.str_field("type")? != "LIMIT"
            || order.str_field("timeInForce")? != "GTC"
            || order.str_field("status")? != "NEW"
            || !qty.is_positive()
            || !price.is_positive()
            || !Qty::parse(order.str_field("executedQty")?)?.is_zero()
            || self
                .venue_index
                .contains_key(&self.venue_order_key(&instrument, &native))
            || alias.is_some_and(|id| {
                id.is_empty()
                    || id.len() > 36
                    || !id.is_ascii()
                    || self.client_index.contains_key(id)
            })
        {
            return Err(invalid());
        }
        let key = Json::object()
            .set("account", Json::str(scope.account.as_str()))
            .set("native_account_uid", Json::int(uid))
            .set("venue", Json::str(scope.venue.as_str()))
            .set("product", Json::str(scope.product.as_str()))
            .set("instrument", Json::str(instrument.as_str()))
            .set("native_id_type", Json::str("ORDER_ID"))
            .set("native_id", Json::str(native));

        // The closed fixture attests one order and no other quote locks. The
        // venue's locked principal is already absent from its free balance.
        let quote = &self.config.quote;
        let mut balance = None;
        for row in wallet
            .get("balances")
            .and_then(Json::as_array)
            .ok_or_else(invalid)?
        {
            if row.str_field("asset")? == quote.as_str() && balance.replace(row).is_some() {
                return Err(invalid());
            }
        }
        let row = balance.ok_or_else(invalid)?;
        let free = Cash::parse(row.str_field("free")?)?;
        let locked = Cash::parse(row.str_field("locked")?)?;
        let principal = price.mul_qty_ceil(qty)?;
        let maker = Bps::new(wallet.int_field("makerCommission")?)?;
        let taker = Bps::new(wallet.int_field("takerCommission")?)?;
        let bound = Bps::new(self.config.fee_bps.0.max(maker.0).max(taker.0))?;
        let (fee, required) = self.spot_buy_hold(principal, bound)?;
        if free.is_negative()
            || locked.is_negative()
            || locked > principal
            || !principal.is_positive()
            || maker.0 < 0
            || taker.0 < 0
        {
            return Err(invalid());
        }
        let extra = required.checked_sub(locked)?;
        let available = free.checked_sub(extra)?.max(Cash::ZERO);
        let mut missing = vec![
            Json::str("original_client_id"),
            Json::str("execution_owner"),
        ];
        if alias.is_none() {
            missing.push(Json::str("current_client_id"));
        }
        let payload = Json::object()
            .set("disposition", Json::str("EXTERNAL_ORDER_OBSERVED"))
            .set("schema", Json::str("myrmeon-external-spot-order/1"))
            .set("range_event_id", Json::str(range.event_id.hex()))
            .set("native_key", key.clone())
            .set("attribution", Json::str("EXTERNAL"))
            .set("execution_state", Json::str("OPEN"))
            .set("native_status", Json::str("NEW"))
            .set("original_client_id", Json::Null)
            .set("current_client_id", alias.map_or(Json::Null, Json::str))
            .set("list_id", Json::Null)
            .set("child_ids", Json::array(vec![]))
            .set("missing", Json::array(missing))
            .set("source", Json::str("BINANCE_SPOT_ACCOUNT_OPEN_ORDERS"))
            .set(
                "coverage",
                Json::str("CONTROLLED_ACCOUNT_SINGLE_COMPLETE_PAGE"),
            )
            .set("observed_at_ms", Json::int(cut))
            .set("order_updated_at_ms", Json::int(observed))
            .set("side", Json::str("BUY"))
            .set("price", Json::str(price.to_canonical()))
            .set("original_qty", Json::str(qty.to_canonical()))
            .set("cumulative_qty", Json::str("0"))
            .set("remaining_qty", Json::str(qty.to_canonical()))
            .set("asset", Json::str(quote.as_str()))
            .set("principal", Json::str(principal.to_canonical()))
            .set("fee_upper_bps", Json::int(bound.0))
            .set("fee_hold", Json::str(fee.to_canonical()))
            .set("required_hold", Json::str(required.to_canonical()))
            .set("venue_lock_overlap", Json::str(locked.to_canonical()))
            .set("additional_hold", Json::str(extra.to_canonical()))
            .set("available_at_cut", Json::str(available.to_canonical()))
            .set("evidence", evidence.clone());
        Ok(Observation {
            key: Digest::of_json(&key),
            payload,
            quote_total: free.checked_add(locked)?,
        })
    }

    fn check_external_order_cut(&self, observation: &Observation) -> Result<()> {
        if self.account_observations.spot_inventory.is_some()
            || self.client_range_pending()
            || self
                .client_range_head()
                .is_none_or(|head| head.stream_epoch >= self.stream_epoch)
            || !self.account_observations.external_orders.is_empty()
            || self.orders_with_obligations().next().is_some()
            || !self
                .ledger
                .allocated_reserved(&self.config.quote)?
                .is_zero()
            || self.ledger.total(&self.config.quote)? != observation.quote_total
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Only the private controlled recovery adapter may originate this transition.
    /// Repeated readback of exactly the same observation produces no new event.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn observe_external_spot_order(
        &mut self,
        evidence: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if self.account_observations.spot_inventory.is_some() {
            return Err(invalid());
        }
        let observation = self.external_spot_observation(evidence)?;
        if let Some(old) = self
            .account_observations
            .external_orders
            .get(&observation.key)
        {
            return if old.payload.get("evidence") == Some(evidence) {
                Ok(false)
            } else {
                Err(invalid())
            };
        }
        self.check_external_order_cut(&observation)?;
        if logical.timeline_id != self.timeline
            || logical.ticks_ns < 0
            || mono.ticks_ns < 0
            || mono.boot_namespace.is_empty()
            || self.auth_generation > i64::MAX as u64
            || self.seq >= i64::MAX as u64
            || self.financial_revision >= i64::MAX as u64
        {
            return Err(invalid());
        }
        let payload = bind_envelope(observation.payload, self.auth_generation, logical, mono);
        self.issue_account_observation(payload, None, None, logical, mono);
        let event = self.outbox.last().expect("account observation just issued");
        self.account_observations
            .external_orders
            .insert(observation.key, event.clone());
        Ok(true)
    }

    fn external_event(&self, event: &DomainEvent) -> Result<Observation> {
        let row =
            self.external_spot_observation(event.payload.get("evidence").ok_or_else(invalid)?)?;
        let binding = bind_envelope(
            row.payload.clone(),
            event.auth_generation,
            &event.logical_time,
            &event.mono_time,
        );
        let range = self.client_range_head().ok_or_else(invalid)?;
        if binding != event.payload
            || event.event_type != DomainEventType::RecoveryObserved
            || event.domain_id != self.config.descriptor.risk_domain
            || event.logical_run != self.config.logical_run
            || event.sequence <= range.sequence
            || event.stream_epoch <= range.stream_epoch
            || event.stream_epoch > self.stream_epoch
            || event.auth_generation > self.auth_generation
            || event.logical_time.ticks_ns < 0
            || event.mono_time.ticks_ns < 0
            || event.mono_time.boot_namespace.is_empty()
            || event.order_ref.is_some()
            || event.fill_ref.is_some()
            || event.attempt_ref.is_some()
            || event.strategy_instance.is_some()
            || !event.causal_refs.is_empty()
            || event.provenance != "economic-core"
            || event.logical_time.timeline_id != self.timeline
        {
            return Err(invalid());
        }
        Ok(row)
    }

    pub(super) fn replay_external_order(&mut self, event: &DomainEvent) -> Result<()> {
        let row = self.external_event(event)?;
        self.check_external_order_cut(&row)?;
        self.account_observations
            .external_orders
            .insert(row.key, event.clone());
        Ok(())
    }

    pub(super) fn validate_external_orders(&self) -> Result<()> {
        if self.account_observations.external_orders.len() > 1 {
            return Err(invalid());
        }
        for (key, event) in &self.account_observations.external_orders {
            let row = self.external_event(event)?;
            if row.key != *key
                || event.sequence > self.seq
                || event.financial_revision > self.financial_revision
                || event.financial_revision == 0
                || event.sequence == self.seq && self.last_event_id != Some(event.event_id)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}
