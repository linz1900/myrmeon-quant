//! Explicitly opted-in local PAPER only. A wallet can corroborate the exact
//! simulator fee or its full reversal. It cannot select a new cash amount.
use super::*;

pub(in crate::core) const REVERSED: &str = "LOCAL_PAPER_QUOTE_FEE_REVERSED_V1";

impl Entry {
    pub(super) fn verify_reversal(&self, row: &Json) -> Result<()> {
        let first = self.charge.as_ref().ok_or_else(invalid)?;
        let id = row.str_field("fact_id")?;
        let at = row.int_field("at_ns")?;
        if !first.fee.is_positive()
            || first.fee != self.held
            || id == first.id
            || id.is_empty()
            || id.len() > 128
            || !id.bytes().all(|b| b.is_ascii_graphic())
            || at <= first.at_ns
            || *row
                != Json::object()
                    .set("schema", Json::str("local-paper-quote-reversal/1"))
                    .set("hold", self.anchor())
                    .set("fact_id", Json::str(id))
                    .set(
                        "replaces",
                        Json::str(Digest::of_json(&self.fact(first)).hex()),
                    )
                    .set("fee", Json::str("0"))
                    .set("at_ns", Json::int(at))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn reversal_effect(&self, row: &Json) -> Json {
        Json::object()
            .set("disposition", Json::str(REVERSED))
            .set("fact", row.clone())
            .set("refunded", Json::str(self.held.to_canonical()))
    }
}

impl EconomicCore {
    pub(super) fn local_quote_profile(&self) -> bool {
        let d = &self.config.descriptor;
        self.config.risk_contract_version == "local-paper-quote/1"
            && self.config.client_namespace == "local"
            && self.timeline.as_str() == "local"
            && d.mode == Mode::Paper
            && d.product == Product::Spot
            && d.spot_fees == SpotFeePolicy::Quote
            && d.domain_id.as_str() == "local"
            && d.risk_domain.as_str() == "cash"
            && d.stream_epoch == 1
            && self.stream_epoch == 1
    }

    /// Preserve the original venue execution. Only the dispatched copy is
    /// gross-only and its independent hold must match the cumulative ceiling.
    pub fn stage_local_paper_buy(
        &mut self,
        original: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        if !self.local_quote_profile() || original.provenance != "sim-venue" {
            return Err(invalid());
        }
        let mut gross = original.clone();
        gross.fee = Cash::ZERO;
        let mut candidate = self.clone();
        let hold = candidate.stage_paper_quote_fill(&gross, logical, mono)?;
        if hold.str_field("reserved")? != original.fee.to_canonical() {
            return Err(invalid());
        }
        *self = candidate;
        Ok(hold)
    }

    /// The statement must cover all fee identities, including corrections
    /// already seen. No new fact becomes visible on partial or disputed input.
    pub fn reconcile_local_paper_quotes(
        &mut self,
        statement: &Json,
        reversals: &[Json],
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<(usize, Cash)> {
        if !self.local_quote_profile()
            || self.timeline != logical.timeline_id
            || statement.int_field("cutoff_ns")? != logical.ticks_ns
        {
            return Err(invalid());
        }
        let fees = statement.get("paper_first_fees").ok_or_else(invalid)?;
        let page = Json::object()
            .set("schema", Json::str("myrmeon-paper-first-fees/1"))
            .set("statement", statement.clone())
            .set("fees", fees.clone());
        let mut staged = self.clone();
        let mut refund = Cash::ZERO;
        let mut seen = BTreeSet::new();
        let mut changes = 0;
        // A reversal must point at an already posted first charge, never an
        // unconfirmed fee on this page. A repeat cannot manufacture credit.
        for row in reversals {
            let key = Self::local_reversal_key(row)?;
            let entry = staged.paper_fees.entries.get(&key).ok_or_else(invalid)?;
            seen.insert(key);
            if entry.reversal.as_ref() == Some(row) {
                continue;
            }
            entry.verify_reversal(row)?;
            let order = staged.orders.get(&entry.order).ok_or_else(invalid)?;
            let payload = entry.reversal_effect(row);
            let (id, attempt, owner, held) = (
                entry.order,
                order.attempt_id,
                entry.owner.clone(),
                entry.held,
            );
            staged.financial_revision = staged
                .financial_revision
                .checked_add(1)
                .ok_or_else(invalid)?;
            staged.next_sequence();
            let event = staged.issue_event(
                DomainEventType::RecoveryObserved,
                payload,
                Some(id),
                attempt,
                Some(key),
                Some(owner),
                logical,
                mono,
            );
            staged.post_local_reversal(&event)?;
            staged.emit(event);
            refund = refund.checked_add(held)?;
            changes += 1;
        }
        if staged
            .paper_fees
            .entries
            .values()
            .any(|entry| entry.reversal.is_some() && !seen.contains(&entry.key))
        {
            return Err(invalid());
        }
        changes += staged.reconcile_quote_page(&page, logical, mono)?;
        staged.check_integrity_state()?;
        *self = staged;
        Ok((changes, refund))
    }

    fn local_reversal_key(row: &Json) -> Result<Digest> {
        Digest::parse_hex(row.get("hold").ok_or_else(invalid)?.str_field("fill_ref")?)
    }

    fn post_local_reversal(&mut self, event: &DomainEvent) -> Result<()> {
        let row = event.payload.get("fact").ok_or_else(invalid)?;
        let key = Self::local_reversal_key(row)?;
        let entry = self.paper_fees.entries.get(&key).ok_or_else(invalid)?;
        entry.verify_reversal(row)?;
        let id = row.str_field("fact_id")?;
        let order = self.orders.get(&entry.order).ok_or_else(invalid)?;
        if !self.local_quote_profile()
            || entry.reversal.is_some()
            || self.account_observations.disputed_fill(key)
            || self.paper_fees.facts.contains(id)
            || self.fill_index.get(&key) != Some(&entry.order)
            || order.strategy != entry.owner
            || event.order_ref != Some(entry.order)
            || event.strategy_instance.as_ref() != Some(&entry.owner)
            || event.attempt_ref != order.attempt_id
            || event.fill_ref != Some(key)
            || event.logical_time.timeline_id != self.timeline
            || row.int_field("at_ns")? > event.logical_time.ticks_ns
            || event.payload != entry.reversal_effect(row)
            || order.fees < entry.held
            || self.capital.transfer_flows.contains_key(&entry.owner)
        {
            return Err(invalid());
        }
        let order_fees = order.fees.checked_sub(entry.held)?;
        let book = self.ledger.strategy_mut(&entry.owner)?;
        let lot = book
            .lots
            .iter_mut()
            .find(|lot| lot.fill_ref == Some(key))
            .ok_or_else(invalid)?;
        if book.fees_paid < entry.held
            || lot.qty != lot.delivered
            || lot.delivered != Cash::from(entry.original.qty)
            || lot.entry_fee != entry.held
        {
            return Err(invalid());
        }
        book.assets.credit_free(&self.config.quote, entry.held)?;
        book.fees_paid = book.fees_paid.checked_sub(entry.held)?;
        lot.entry_fee = Cash::ZERO;
        self.orders.get_mut(&entry.order).expect("known order").fees = order_fees;
        self.paper_fees.facts.insert(id.into());
        self.paper_fees
            .entries
            .get_mut(&key)
            .expect("known charge")
            .reversal = Some(row.clone());
        Ok(())
    }

    pub(in crate::core) fn replay_local_fee_reversal(&mut self, event: &DomainEvent) -> Result<()> {
        self.post_local_reversal(event)?;
        self.financial_revision = self.financial_revision.checked_add(1).ok_or_else(invalid)?;
        Ok(())
    }
}
