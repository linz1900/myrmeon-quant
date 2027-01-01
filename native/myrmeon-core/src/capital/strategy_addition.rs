//! One private contract confirmation can admit its own new account-funded
//! book. The existing grant is the only source for all other permissions.
use super::*;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "unverified desk strategy addition",
    }
}

impl CapitalContract {
    pub fn adds_strategy(&self) -> bool {
        self.definition.get("add_strategy_v1").is_some()
    }

    pub(super) fn check_strategy_addition(&self) -> Result<()> {
        let Some(review) = self.definition.get("add_strategy_v1") else {
            return Ok(());
        };
        let digest = Digest::parse_hex(review.str_field("grant_sha256")?)?;
        if self.generation != 1
            || !self.shared_quote()
            || self.strategy.as_str() == DESK
            || self.definition.get("position_transfer").is_some()
            || self.account_task() != Some(review.str_field("task_id")?)
            || self.strategy.as_str() != review.str_field("strategy_id")?
            || review.as_object().is_none_or(|fields| fields.len() != 3)
            || digest.hex() != review.str_field("grant_sha256")?
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl CapitalGrant {
    pub(crate) fn with_added_strategy(&self, contract: &CapitalContract) -> Result<Self> {
        contract.check_strategy_addition()?;
        let review = field(&contract.definition, "add_strategy_v1")?;
        let mut next = self.clone();
        if self.revoked
            || self.principal != "private-operator"
            || self.account_liability != CapitalAccountLiability::AllocatedCapital
            || review.str_field("grant_sha256")? != Digest::of_json(&self.to_json()).hex()
            || !next
                .desk_source
                .as_mut()
                .ok_or_else(invalid)?
                .admit_new_strategy(review.str_field("task_id")?, &contract.strategy)
        {
            return Err(invalid());
        }
        Ok(next)
    }

    fn remove_addition(&mut self, contract: &CapitalContract) -> Result<()> {
        let task = contract.account_task().ok_or_else(invalid)?;
        if !self
            .desk_source
            .as_mut()
            .ok_or_else(invalid)?
            .remove_added_strategy(task, &contract.strategy)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl CapitalState {
    // Original grant and extension proofs bind the membership at their own
    // sequences. Only verified activations from this generation can unwind it.
    pub(crate) fn undo_later_additions(
        &self,
        grant: &mut CapitalGrant,
        sequence: u64,
    ) -> Result<()> {
        for command in self.strategy_additions.iter().rev() {
            let CapitalAction::ActivateContract { contract, .. } = &command.action else {
                return Err(invalid());
            };
            if self
                .receipt(&command.command_id)
                .ok_or_else(invalid)?
                .sequence
                > sequence
            {
                grant.remove_addition(contract)?;
            }
        }
        Ok(())
    }

    pub(super) fn restore_strategy_additions(&mut self) -> Result<()> {
        let Some(current) = self.grant() else {
            return if self.strategy_additions.is_empty() {
                Ok(())
            } else {
                Err(invalid())
            };
        };
        let recorded = self
            .receipts
            .values()
            .filter(|r| {
                r.effect.get("add_strategy_v1").is_some()
                    && r.effect.uint_field("grant_generation") == Ok(current.generation)
            })
            .count();
        // Even if a damaged snapshot loses both an addition receipt and its
        // proof, an installed first-generation contract must still have a link.
        let mut installed: BTreeSet<_> = self
            .contracts
            .values()
            .filter(|(bound, contract)| bound == &current.grant && contract.adds_strategy())
            .map(|(_, contract)| &contract.strategy)
            .collect();
        if recorded != self.strategy_additions.len() || recorded < installed.len() {
            return Err(invalid());
        }
        if recorded == 0 {
            return Ok(());
        }
        let mut prior = current.clone();
        prior.revoked = false;
        let mut pending_grant = None;
        let mut upper = u64::MAX;
        let mut terms = BTreeMap::new();
        for r in self.receipts.values() {
            if let Some(extension) = r.grant_extension()? {
                if extension.grant == current.grant {
                    terms.insert(r.sequence, extension.previous_expires_at_ms);
                }
            }
        }
        for command in self.strategy_additions.iter().rev() {
            let CapitalAction::ActivateContract { grant, contract } = &command.action else {
                return Err(invalid());
            };
            let receipt = self.receipt(&command.command_id).ok_or_else(invalid)?;
            let owner = &contract.strategy;
            let task = contract.account_task().ok_or_else(invalid)?;
            let (bound, latest) = self.contracts.get(owner).ok_or_else(invalid)?;
            if grant != &current.grant
                || bound != grant
                || !contract.adds_strategy()
                || receipt.sequence >= upper
                || receipt.sequence == 0
                || receipt.command_digest != Digest::of_json(&command.to_json())
                || receipt.effect.get("add_strategy_v1")
                    != contract.definition.get("add_strategy_v1")
                || receipt.effect.uint_field("grant_generation") != Ok(current.generation)
                || receipt.effect.str_field("contract_id")? != contract.contract_id
                || self.contract_books.get(&contract.contract_id) != Some(owner)
                || latest.allocation_id != contract.allocation_id
                || latest.generation == 1 && latest != contract
                || !self.belongs_to_task(owner, task)
            {
                return Err(invalid());
            }
            // The earliest later extension reviewed exactly the prior term.
            // This also covers an intent whose ACK never arrived.
            if let Some((_, deadline)) = terms.range(receipt.sequence..).next() {
                prior.expires_at_ms = Some(*deadline);
            }
            prior.remove_addition(contract)?;
            prior.with_added_strategy(contract)?;
            if let Some(p) = self
                .pending
                .as_ref()
                .filter(|p| p.command_id == command.command_id)
            {
                if upper != u64::MAX
                    || current.revoked
                    || p.all_managed
                    || p.affected_strategies != BTreeSet::from([owner.clone()])
                {
                    return Err(invalid());
                }
                pending_grant = Some(Box::new(prior.clone()));
            }
            installed.remove(owner);
            upper = receipt.sequence;
        }
        if !installed.is_empty() {
            return Err(invalid());
        }
        if let Some(pending) = &mut self.pending {
            pending.prior_membership = pending_grant;
        }
        Ok(())
    }
}
