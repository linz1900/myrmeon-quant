//! Resume a caller-pinned prefix, including explicit local fee holds. The reconstructed
//! counterparty and journal are private staging state until the last check.
use super::*;

impl Run<'_> {
    pub(super) fn restore(
        mut self,
        prior: &Json,
        source: &mut LocalDepth,
        clock: &VirtualClock,
        restored: usize,
    ) -> Result<Self> {
        if prior.str_field("schema")? != self.result_schema
            || prior.str_field("input_sha256")? != self.request.hex()
            || prior.str_field("mode")? != self.mode.as_str()
        {
            return Err(mismatch("local continuation identity"));
        }
        let journal = array(prior, "journal")?;
        let responses = array(prior, "responses")?;
        let submissions = prior.uint_field::<usize>("submissions")?;
        if submissions > responses.len() || responses.len() > MAX_DECISIONS {
            return Err(mismatch("invalid local order counts"));
        }
        // The staging Core audits the pinned deterministic rules and risk
        // in isolation. A separate opening Core consumes only the verified
        // Journal. No historical on_event or placement is dispatched.
        let opening = self.core.clone();
        if let Some(profile) = &mut self.charges {
            profile.queue_history(prior)?;
        }
        let (possible_counts, _) =
            self.audit_history(source, clock, restored, journal, responses, None)?;
        // Invocation-only submission counts must describe a complete suffix.
        // Check the entire canonical projection, including both the journal
        // and the compact image, before using any supplied recovery state.
        if !possible_counts.contains(&(responses.len() - submissions))
            || self.report(submissions)? != *prior
        {
            return Err(mismatch("local prefix projection"));
        }
        self.verify_checkpoint(opening, prior)?;
        Ok(self)
    }

    pub(super) fn verify_checkpoint(&mut self, opening: EconomicCore, prior: &Json) -> Result<()> {
        let events = array(prior, "journal")?
            .iter()
            .map(DomainEvent::from_json)
            .collect::<Result<Vec<_>>>()?;
        let replayed = opening.replay_owned_batch(&events)?;
        let checkpoint = EconomicCore::from_recovery_image(field(prior, "checkpoint")?.clone())?;
        let state = self.core.recovery_image()?;
        if checkpoint.recovery_image()? != state || replayed.recovery_image()? != state {
            return Err(mismatch("local checkpoint state"));
        }
        self.core = checkpoint;
        Ok(())
    }

    // Reconstruct observable state and compare every admission against the
    // durable prefix. A lost response can affect only the final posting.
    pub(super) fn audit_history(
        &mut self,
        source: &mut LocalDepth,
        clock: &VirtualClock,
        restored: usize,
        journal: &[Json],
        responses: &[Json],
        witnesses: Option<&[committed::Placement]>,
    ) -> Result<(BTreeSet<usize>, Option<std::ops::Range<usize>>)> {
        let mut possible_counts = BTreeSet::from([0]);
        let mut last_posting = None;
        for _ in 0..restored {
            let (row, cut) = self.advance(source, clock)?;
            self.audit_book(&row, &cut, journal, responses, witnesses, &mut last_posting)?;
            self.replay_charge_pages(clock)?;
            possible_counts.insert(self.responses.len());
        }
        Ok((possible_counts, last_posting))
    }

    // Shared by finite histories and interleaved streams. A reference frame
    // never enters this function and cannot create a target decision.
    pub(super) fn audit_book(
        &mut self,
        row: &NormalizedMarketEvent,
        cut: &MarketCut,
        journal: &[Json],
        responses: &[Json],
        witnesses: Option<&[committed::Placement]>,
        last_posting: &mut Option<std::ops::Range<usize>>,
    ) -> Result<()> {
        let now = &row.logical_time;
        let trigger = self.trigger(row, cut)?;
        for index in 0..self.actors.len() {
            let start = self.journal.len();
            let input = self.strategy_input(index, row, cut, &trigger)?;
            let actor = &mut self.actors[index];
            let before = actor.state.digest();
            let actions = if let Some(signal) = &self.signal {
                signal.actions(actor, &input, self.processed)?
            } else {
                if !actor.engine.observe_cut(&mut actor.state, cut)? {
                    return Err(mismatch("duplicate local input"));
                }
                actor.engine.actions_for_observation(&actor.state, &input)?
            };
            let expected = self.proposal(index, &trigger, cut, actions, before)?;
            let receipt = self.admit(&expected, now)?;
            let batch = &self.journal[start..];
            let original = journal
                .get(start..self.journal.len())
                .ok_or_else(|| mismatch("missing local decision"))?;
            if !batch
                .iter()
                .zip(original)
                .all(|(e, raw)| &e.to_json() == raw)
            {
                return Err(mismatch("local decision origin or risk result"));
            }
            self.receipt(index, &receipt)?;
            for order in &receipt.order_refs {
                let response = responses
                    .get(self.responses.len())
                    .ok_or_else(|| mismatch("missing local response"))?;
                if field(response, "order")? != &order.to_json() {
                    return Err(mismatch("local response identity"));
                }
                let reports = array(response, "reports")?
                    .iter()
                    .map(VenueReport::from_json)
                    .collect::<Result<Vec<_>>>()?;
                history::restore_response(&mut self.venue, order, &reports, now)?;
                self.transport(order, now)?;
                if let Some(evidence) = witnesses {
                    let proof = evidence
                        .get(self.responses.len())
                        .ok_or_else(|| mismatch("missing placement evidence"))?;
                    proof.verify(&self.core, self.terms, order, &reports)?;
                }
                let start = self.journal.len();
                let boundary = self.settle(order, &reports, now, Some(journal.len()))?;
                *last_posting = boundary.then_some(start..self.journal.len());
            }
        }
        self.balanced()
    }
}
