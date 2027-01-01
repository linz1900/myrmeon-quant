//! Cash sharing is local to one economic domain and its settlement currency.
//! The journaled order is the cause of the draw. Live admission and replay
//! visit the same ordered source books. No external transfer or fee is created.
use super::*;

impl EconomicCore {
    pub(super) fn shared_flow(&self, owner: &StrategyId) -> Cash {
        self.ledger.shared_net.get(owner).copied().unwrap_or_default()
    }

    fn participates(&self, owner: &StrategyId) -> bool {
        if owner.as_str() == crate::capital::DESK {
            return self.capital.confirmed_grant().is_some_and(|g| g.desk_source.is_some())
                && self.capital.pending.as_ref().is_none_or(|p| !p.affected_strategies.contains(owner));
        }
        self.capital.confirmed_contract(owner).is_some_and(|c| c.shared_quote())
    }

    // The original desk keeps access to released funds after its delegation
    // expires. This is a cash-source rule, never a placement lease. Do not
    // borrow from active private allocations or unconfirmed postings.
    fn pool_reader(&self, owner: &StrategyId) -> bool {
        if owner.as_str() != crate::capital::DESK {
            return self.participates(owner);
        }
        self.desk_source_active()
            && self.capital.pending.as_ref()
            .is_none_or(|p| !p.all_managed && !p.affected_strategies.contains(owner))
    }

    fn pool_source(&self, source: &StrategyId) -> bool {
        if self.participates(source) { return true; }
        let state = &self.capital;
        let Some(allocation) = state.allocation_for_strategy(source) else { return false };
        // Revocation ends delegation, not the original desk's ownership.
        // Include confirmed allocations even if activation never happened.
        // ACK gates the complete grant so no in-flight credit can be reused.
        if state.grant().is_some_and(|g| g.revoked || state.grant_expired()) {
            return self.desk_source_active() && allocation.revolving.is_some()
                && state.pending.as_ref().is_none_or(|p| !p.all_managed && !p.affected_strategies.contains(source));
        }
        let Some(contract) = state.contract(source) else { return false };
        // cancellation_grant checks the original delegation lineage and
        // pending ACKs even when the placement authority has ended.
        if state.cancellation_grant(source).is_none()
            || allocation.allocation_id != contract.allocation_id {
            return false;
        }
        if let Some(book) = &allocation.revolving {
            return self.desk_source_active() && book.closed_contract_generation == contract.generation;
        }
        state.expired_fixed.contains(source) || state.cancellation_grant(source)
            .is_some_and(|bound| bound.generation <= state.expired_grant_generation)
    }

    /// Only settled free quote participates. Existing locks, receivables,
    /// collateral, unallocated balances and unrelated books stay separate.
    pub fn spendable_cash(&self, owner: &StrategyId) -> Result<Cash> {
        let quote = &self.config.quote;
        let Some(book) = self.ledger.strategy(owner) else { return Ok(Cash::ZERO) };
        let own = book.assets.balance(quote);
        if !own.settlement_due.is_zero() { return Ok(Cash::ZERO); }
        if !self.pool_reader(owner) { return Ok(own.free); }
        let mut free = own.free;
        for (other, source) in self.ledger.strategies() {
            if other != owner && self.pool_source(other) {
                let b = source.assets.balance(quote);
                if b.settlement_due.is_zero() {
                    free = free.checked_add(b.free)?;
                }
            }
        }
        Ok(free)
    }

    /// Strategy sizing uses the same funded and authorized room as admission.
    pub fn order_cash_capacity(&self, owner: &StrategyId) -> Result<Cash> {
        let free = self.spendable_cash(owner)?;
        Ok(self.shared_headroom(owner, Cash::ZERO)?.map_or(free, |room| free.min(room)))
    }

    /// A shared allocation identifies the strategy and its performance basis.
    /// Its task and grant still bound simultaneous deployment across all books.
    /// For a first-write recheck the candidate is already in the ledger.
    pub(super) fn shared_headroom(&self, owner: &StrategyId, posted: Cash) -> Result<Option<Cash>> {
        let Some(allocation) = self.capital.allocation_for_strategy(owner) else { return Ok(None) };
        let shared = self.participates(owner);
        // In a mixed desk, a later dedicated order must see the same task
        // and grant usage as the order that drew from the account first.
        // Keep the dedicated book ceiling and its private cash source too.
        if !shared && (self.capital.confirmed_contract(owner).is_none()
            || !self.capital.contracts().any(|c| c.account_task().is_some())) {
            return Ok(None);
        }
        let grant = self.capital.confirmed_grant().ok_or(EconError::Conflict {what: "missing shared grant"})?;
        let limit = grant.task_limits.get(&allocation.task_id).ok_or(EconError::Conflict {what: "missing shared task"})?;
        let mut task = Cash::ZERO;
        let mut managed = Cash::ZERO;
        let mut own = Cash::ZERO;
        let mut account_used = false;
        for a in self.capital.allocations() {
            let (_, mut used) = self.capital_book_amounts(&a.strategy)?;
            if &a.strategy == owner {
                used = used.checked_sub(posted)?;
                own = used;
            }
            account_used |= used.is_positive() && a.revolving.as_ref().is_some_and(|r| r.account_free);
            managed = managed.checked_add(used)?;
            if a.task_id == allocation.task_id { task = task.checked_add(used)?; }
        }
        if !shared && !account_used { return Ok(None); }
        let mut remaining = limit.max_principal.checked_sub(task)?.min(
            grant.principal_limit.unwrap_or(self.config.capital.cap).checked_sub(managed)?);
        if !shared {
            remaining = remaining.min(self.capital.trading_limit(allocation)?.checked_sub(own)?);
        }
        if grant.desk_source.is_some() {
            // The desk is outside the managed grant but still consumes the
            // same account ceiling. Count its personal orders and cost lots
            // exactly as check_capital does, including reserved quote fees.
            let desk = self.ledger.strategy(&StrategyId::new(crate::capital::DESK)?)
                .ok_or(EconError::Conflict { what: "missing shared desk" })?;
            let personal = desk.deployed_cost(desk.assets.balance(&self.config.quote).reserved,
                !self.untracked_lot_edits)?;
            remaining = remaining.min(self.config.capital.cap.checked_sub(managed.checked_add(personal)?)?);
        }
        Ok(Some(remaining.max(Cash::ZERO)))
    }

    /// Stage the entire write set before touching any book. The caller is
    /// already inside the single-writer acceptance or event replay turn.
    pub(super) fn move_shared_quote(&mut self, receiver: &StrategyId, sources: Vec<(StrategyId, Cash)>) -> Result<()> {
        if sources.is_empty() { return Ok(()); }
        let quote = &self.config.quote;
        let mut posts = Vec::with_capacity(sources.len() + 1);
        let mut total = Cash::ZERO;
        for (id, amount) in sources {
            let mut assets = self.ledger.strategy(&id).ok_or(EconError::NotFound {what: "shared source"})?.assets.clone();
            assets.debit_free(quote, amount)?;
            total = total.checked_add(amount)?;
            posts.push((self.shared_flow(&id).checked_sub(amount)?, id, assets));
        }
        let mut target = self.ledger.strategy(receiver).ok_or(EconError::NotFound {what: "shared recipient"})?.assets.clone();
        if !target.balance(quote).settlement_due.is_zero() {
            return Err(EconError::Conflict {what: "shared quote awaiting settlement"});
        }
        target.credit_free(quote, total)?;
        posts.push((self.shared_flow(receiver).checked_add(total)?, receiver.clone(), target));
        for (net, id, assets) in posts {
            self.ledger.strategy_mut(&id)?.assets = assets;
            if net.is_zero() { self.ledger.shared_net.remove(&id); }
            else { self.ledger.shared_net.insert(id, net); }
        }
        Ok(())
    }

    // A transfer receipt can still be waiting for ACK on a different book.
    // Its durable replay has no pending receipt, so replay must use the
    // exact source postings and must never run live source selection again.
    pub(super) fn shared_draw(&self, owner: &StrategyId, amount: Cash, replay: Option<&Json>) -> Result<Vec<(StrategyId, Cash)>> {
        let recorded = replay.map(|p| p.config_object("shared_sources")).transpose()?.flatten();
        let invalid = || EconError::Conflict {what: "invalid shared source postings"};
        if !amount.is_positive() { return if recorded.is_some() { Err(invalid()) } else { Ok(Vec::new()) }; }
        let quote = &self.config.quote;
        let own = self.ledger.strategy(owner).ok_or(EconError::NotFound {what: "strategy book"})?.assets.balance(quote);
        if amount <= own.free { return if recorded.is_some() { Err(invalid()) } else { Ok(Vec::new()) }; }
        if amount > self.spendable_cash(owner)? {
            return Err(EconError::Conflict {what: "insufficient shared cash"});
        }
        let mut need = amount.checked_sub(own.free)?;
        let mut sources = Vec::new();
        if replay.is_some() {
            for (key, value) in recorded.and_then(Json::as_object).ok_or_else(invalid)? {
                let id = StrategyId::new(key)?;
                let take = Cash::parse(value.as_str().ok_or_else(invalid)?)?;
                let b = self.ledger.strategy(&id).ok_or_else(invalid)?.assets.balance(quote);
                if &id == owner || !self.pool_source(&id) || !take.is_positive() || !b.settlement_due.is_zero()
                    || take > b.free || take > need || value.as_str() != Some(take.to_canonical().as_str()) {
                    return Err(invalid());
                }
                sources.push((id, take));
                need = need.checked_sub(take)?;
            }
            return if need.is_zero() { Ok(sources) } else { Err(invalid()) };
        }
        for (id, book) in self.ledger.strategies() {
            if id == owner || !self.pool_source(id) { continue; }
            let b = book.assets.balance(quote);
            if !b.settlement_due.is_zero() || !b.free.is_positive() { continue; }
            let take = b.free.min(need);
            sources.push((id.clone(), take));
            need = need.checked_sub(take)?;
            if need.is_zero() { break; }
        }
        if !need.is_zero() { return Err(EconError::Conflict {what: "incomplete shared draw"}); }
        Ok(sources)
    }

    pub(super) fn draw_payload(row: Json, draw: &[(StrategyId, Cash)]) -> Json {
        if draw.is_empty() { return row; }
        row.set("shared_sources", Json::Object(draw.iter().map(|(id, amount)|
            (id.as_str().to_owned(), Json::str(amount.to_canonical()))).collect()))
    }

    pub(super) fn replay_draw(&mut self, refs: &[ApprovedOrderRef], payload: &Json) -> Result<()> {
        let Some(first) = refs.first() else {
            return if payload.get("shared_sources").is_some() {
                Err(EconError::Conflict {what: "no order for shared draw"})
            } else { Ok(()) };
        };
        let owner = &first.strategy_instance;
        let mut total = Cash::ZERO;
        for order in refs {
            if &order.strategy_instance != owner { return Err(EconError::Conflict {what: "mixed draw owners"}); }
            total = total.checked_add(order.reserved_cash)?;
        }
        self.move_shared_quote(owner, self.shared_draw(owner, total, Some(payload))?)
    }

    /// Released cash and settled proceeds restore the contributing books
    /// before they become withdrawable principal. This is independent of
    /// whether the original grant can still accept new orders.
    pub(super) fn settle_shared_quote(&mut self, owner: &StrategyId) -> Result<()> {
        let net = self.shared_flow(owner);
        if !net.is_positive() { return Ok(()); }
        let mut repay = net.min(self.ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "shared settlement book",
        })?.assets.balance(&self.config.quote).free);
        if !repay.is_positive() { return Ok(()); }
        let mut recipients = Vec::new();
        for (id, flow) in &self.ledger.shared_net {
            if !flow.is_negative() { continue; }
            let b = self.ledger.strategy(id).ok_or(EconError::NotFound {what: "shared source"})?;
            if !b.assets.balance(&self.config.quote).settlement_due.is_zero() { continue; }
            let amount = repay.min(flow.abs()?);
            recipients.push((id.clone(), amount));
            repay = repay.checked_sub(amount)?;
            if repay.is_zero() { break; }
        }
        for (id, amount) in recipients {
            self.move_shared_quote(&id, vec![(owner.clone(), amount)])?;
        }
        Ok(())
    }
}
