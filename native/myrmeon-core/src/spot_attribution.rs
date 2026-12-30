//! Reconcile a reserved local attempt with a previously external open
//! order. Never create a binding from the inventory or issue a posting.
use super::*;

pub(super) fn receipts(event: &DomainEvent) -> Result<Vec<VenueReport>> {
    if inventory_schema(event)? != ATTRIBUTED {
        return Ok(Vec::new());
    }
    let rows = array(&event.payload, "placement_receipts")?;
    if rows.is_empty() || rows.len() > MAX_ROWS {
        return Err(invalid());
    }
    rows.iter().map(VenueReport::from_json).collect()
}

fn identity(scan: &SpotInventoryScan, ack: &VenueReport) -> Json {
    scan.scope()
        .set("instrument", Json::str(ack.instrument.as_str()))
        .set("native_id_type", Json::str("ORDER_ID"))
        .set("native_id", Json::str(&ack.venue_order_id))
}

fn original_alias(row: &Json, client: &str) -> bool {
    row.str_field("current_client_id") == Ok(client)
        && matches!(row.get("original_client_id"), Some(Json::Null))
}

impl EconomicCore {
    /// Controlled recovery only. The caller must have read back the original
    /// placement receipts from a verified Journal prefix. The cut is not an
    /// approval. Persist it before publishing the updated obligations.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn reconcile_spot_placements(
        &mut self,
        scan: &SpotInventoryScan,
        placements: &[VenueReport],
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if !self.outbox.is_empty() || !self.pending_installs.is_empty() {
            return Err(invalid());
        }
        self.record_spot_cut(scan, logical, mono, ATTRIBUTED, placements, None)
    }

    // Only mutate the temporary carry set. The existing projection checks
    // run on the complete proposed result before a single event is issued.
    pub(super) fn retire_placed_holds(
        &self,
        scan: &SpotInventoryScan,
        carry: &mut Vec<Json>,
        placements: &[VenueReport],
    ) -> Result<()> {
        let old = self
            .account_observations
            .spot_inventory
            .as_deref()
            .ok_or_else(invalid)?;
        if !matches!(inventory_schema(&old.event)?, V4 | ATTRIBUTED)
            || old.projection.bool_field("open_orders_complete") != Ok(true)
            || !self.account_observations.external_orders.is_empty()
            || placements.is_empty()
            || placements.len() > carry.len()
            || placements.len() > MAX_ROWS
            || !self.pending_fills.is_empty()
            || !scan.coverage(scan.cut()?)?
        {
            return Err(invalid());
        }
        let mut released = BTreeSet::new();
        let current: BTreeMap<_, _> = scan
            .pages
            .iter()
            .flat_map(|p| &p.orders)
            .map(|row| Ok((Digest::of_json(&native_key(&scan.scope(), row)?), row)))
            .collect::<Result<_>>()?;
        let prior: BTreeMap<_, _> = carry
            .iter()
            .filter_map(|row| Some((Digest::of_json(row.get("native_key")?), row)))
            .collect();
        let fee = scan.fee_bound(self.config.fee_bps)?;
        for ack in placements {
            let key = identity(scan, ack);
            let id = Digest::of_json(&key);
            let before = prior.get(&id).ok_or_else(invalid)?;
            let now = self.order_fact(
                &key,
                current.get(&id).ok_or_else(invalid)?,
                fee,
                scan.cut()?,
            )?;
            let order = self
                .order_by_client_id(&ack.client_order_id)
                .ok_or_else(invalid)?;
            check_terms(before, &now)?;
            if !released.insert(id)
                || before.get("unresolved_evidence").is_some()
                || before.str_field("execution_state") != Ok("OPEN")
                || before.int_field("observed_at_ms")?
                    != old.projection.int_field("observed_at_ms")?
                || before.int_field("order_updated_at_ms")?
                    > now.int_field("order_updated_at_ms")?
                || !original_alias(before, &ack.client_order_id)
                || !original_alias(&now, &ack.client_order_id)
                || ack.time.ticks_ns
                    > before
                        .int_field("order_updated_at_ms")?
                        .checked_mul(1_000_000)
                        .ok_or_else(invalid)?
                || !matches!(order.state, OrderState::Acked | OrderState::PartiallyFilled)
                || !order.writer_started
                || !order.handed_off
                || order.attempt_id
                    != Some(crate::ids::SendAttemptId::derive(
                        order.id,
                        order.auth_generation,
                        0,
                    ))
                || order.cancel_attempt.is_some()
                || !self.spot_placement_origin(order)
                || self.terminal_disputed(&order.id)
                || order.venue_order_id.as_deref() != Some(&ack.venue_order_id)
                || order.instrument != ack.instrument
                || order.price != ack.price
                || order.filled_qty != amount(&now, "cumulative_qty")?
                || order
                    .fills
                    .iter()
                    .any(|f| f.venue_order_id != ack.venue_order_id)
                || order
                    .fills
                    .iter()
                    .try_fold(Cash::ZERO, |total, f| total.checked_add(f.qty))?
                    != order.filled_qty
            {
                return Err(invalid());
            }
        }
        carry.retain(|row| {
            !row.get("native_key")
                .is_some_and(|key| released.contains(&Digest::of_json(key)))
        });
        Ok(())
    }

    // Replay verifies the old obligations above. A later checkpoint can
    // still verify the immutable receipt against its installed digest and
    // the local order evidence from the cut, even if that order has closed.
    pub(super) fn validate_placements(
        &self,
        scan: &SpotInventoryScan,
        projection: &Json,
        previous: Digest,
        placements: &[VenueReport],
    ) -> Result<()> {
        let matched = projection.get("matched_local_orders").ok_or_else(invalid)?;
        let mut unique = BTreeSet::new();
        if previous == Digest::ZERO
            || placements.is_empty()
            || placements.len() > MAX_ROWS
            || projection.bool_field("open_orders_complete") != Ok(true)
        {
            return Err(invalid());
        }
        for ack in placements {
            let id = Digest::of_json(&identity(scan, ack));
            let row = matched.get(&id.hex()).ok_or_else(invalid)?;
            if !unique.insert(id)
                || ack.provenance != crate::oms::CONTROLLED_SPOT_PLACEMENT
                || ack.kind != VenueReportKind::Accepted
                || ack.venue != scan.venue
                || ack.account != scan.account
                || ack.time.timeline_id != self.timeline
                || ack.time.ticks_ns <= 0
                || ack.native_trade_id.is_some()
                || ack.claim_position.is_some()
                || ack.gross_quote.is_some()
                || !ack.qty.is_zero()
                || !ack.fee.is_zero()
                || ack.fee_asset != self.config.quote
                || !self.installed_reports.contains(&ack.report_digest())
                || row.str_field("client_order_id")? != ack.client_order_id
                || row.str_field("price")? != ack.price.to_canonical()
                || !amount(row, "reserved_debit")?.is_positive()
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}
