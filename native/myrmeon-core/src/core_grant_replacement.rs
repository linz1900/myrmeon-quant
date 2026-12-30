//! Bind a desk replacement review to the owner's exact financial revision
//! and to the contracts retired by CapitalState::retire_grant_contracts.
use super::*;

fn unverifiable() -> EconError {
    EconError::Conflict {
        what: "unverified desk replacement impact",
    }
}

impl EconomicCore {
    /// Read-only counterpart to the desktop replacement preview. The digest
    /// covers prior state only. Posting still checks the requested new terms.
    pub fn reviewed_replacement_digest(&self) -> Result<Digest> {
        let capital = &self.capital;
        let grant = capital.grant().ok_or_else(unverifiable)?;
        let source = grant.desk_source.as_ref().ok_or_else(unverifiable)?;
        if capital.pending.is_some() || grant.revoked || grant.expires_at_ms == Some(0) {
            return Err(unverifiable());
        }
        self.check_desk_origin(grant)?;
        let revision = i64::try_from(self.financial_revision)
            .map_err(|_| EconError::Overflow("desk replacement financial revision"))?;
        let expired = capital.grant_expired();
        let mut contracts = Vec::new();
        // This BTreeMap is keyed by strategy ID, independently of allocation
        // order. Neither a missing Worker nor wall time proves durable closure.
        for (strategy, (bound, contract)) in &capital.contracts {
            let book = capital
                .allocation(&contract.allocation_id)
                .ok_or_else(unverifiable)?;
            let closed = book
                .revolving
                .as_ref()
                .ok_or_else(unverifiable)?
                .closed_contract_generation;
            if &contract.strategy != strategy
                || &book.strategy != strategy
                || capital.books.get(strategy) != Some(&contract.allocation_id)
                || capital.contract_books.get(&contract.contract_id) != Some(strategy)
                || !source.allows(&book.task_id, strategy)
                || contract.kind != CapitalContractKind::Continuous
                || contract.generation == 0
                || contract.expires_at_ms == 0
                || bound.grant_id != grant.grant_id
                || bound.generation == 0
                || bound.generation > grant.generation
                || closed > contract.generation
            {
                return Err(unverifiable());
            }
            if closed == contract.generation {
                continue;
            }
            if expired || bound != &grant.grant {
                return Err(unverifiable());
            }
            contracts.push(
                Json::object()
                    .set("strategy_id", Json::str(strategy.as_str()))
                    .set("allocation_id", Json::str(&contract.allocation_id))
                    .set("contract_id", Json::str(&contract.contract_id))
                    .set("generation", Json::int(contract.generation as i64))
                    .set("expires_at_ms", Json::int(contract.expires_at_ms as i64)),
            );
        }
        let impact = Json::object()
            .set(
                "grant_sha256",
                Json::str(Digest::of_json(&grant.to_json()).hex()),
            )
            .set("generation", Json::int(grant.generation as i64))
            .set("expired", Json::Bool(expired))
            .set("contracts", Json::array(contracts));
        Ok(Digest::of_json(
            &Json::object()
                .set("schema", Json::str("myrmeon-desk-replacement/1"))
                .set("financial_revision", Json::int(revision))
                .set("impact", impact),
        ))
    }

    /// Preview one new Task on a durably expired desk. No cash is posted.
    /// The owner still checks the proposed deadline at authorization time.
    pub fn reviewed_task_addition_digest(&self, next: &CapitalGrant) -> Result<Digest> {
        let current = self.capital.grant().ok_or_else(unverifiable)?;
        if !self.capital.grant_expired() || !self.desk_evidence_clear() {
            return Err(unverifiable());
        }
        let prior_review = self.reviewed_replacement_digest()?;
        let owner = current.validate_task_addition(next)?;
        self.check_desk_origin(next)?;
        if self.capital.books.contains_key(owner) || self.ledger.strategy(owner).is_some()
            || self.orders.obligations().any(|order| &order.strategy == owner)
            || self.capital.task_committed.keys().any(|id| !current.task_limits.contains_key(id))
        {
            return Err(unverifiable());
        }
        Ok(next.task_addition_digest(prior_review))
    }

    pub(super) fn check_desk_replacement(
        &self, next: &CapitalGrant, reviewed: Option<Digest>,
    ) -> Result<()> {
        let Some(current) = self.capital.grant().filter(|g| g.desk_source.is_some()) else {
            return if reviewed.is_some() { Err(unverifiable()) } else { Ok(()) };
        };
        if next.task_limits.len() > current.task_limits.len() {
            let digest = reviewed.ok_or_else(unverifiable)?;
            if self.reviewed_task_addition_digest(next)? != digest {
                return Err(EconError::Conflict { what: "desk Task addition review is stale" });
            }
            return Ok(());
        }
        if let Some(digest) = reviewed {
            if self.reviewed_replacement_digest()? != digest {
                return Err(EconError::Conflict { what: "desk replacement review is stale" });
            }
        }
        if !self.capital.grant_expired() {
            return current.validate_renewal(next);
        }
        current.validate_expired_renewal(next)?;
        if !current.later_deadline(next) {
            return Err(EconError::Conflict { what: "expired grant requires a new term" });
        }
        Ok(())
    }
}
