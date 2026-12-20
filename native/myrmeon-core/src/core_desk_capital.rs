//! Desk-sourced postings share the existing owner, staged balances, Journal and ACK.
//! Live desk authority is limited to internal principal transfers.
use super::*;
use crate::capital::{RevolvingBook, DESK};

impl EconomicCore {
    pub(in crate::core) fn desk_source_active(&self) -> bool {
        self.capital
            .grant()
            .is_some_and(|g| g.desk_source.is_some())
    }

    pub(super) fn capital_schema(&self, command: &CapitalCommand) -> &'static str {
        if self.desk_source_active()
            || matches!(&command.action, CapitalAction::Authorize(g) if g.desk_source.is_some())
        {
            DESK_SCHEMA
        } else {
            SCHEMA
        }
    }

    fn check_desk_origin(&self, grant: &CapitalGrant) -> Result<()> {
        let d = &self.config.descriptor;
        let desk = StrategyId::new(DESK)?;
        if !matches!(d.mode, Mode::Paper | Mode::LiveControlled | Mode::Live)
            || d.mode == Mode::Live && (grant.max_reinvest_bps != 0
                || !self.capital.contracts.is_empty()
                || !self.capital.contract_books.is_empty()
                || !self.capital.executions.is_empty()
                || !self.capital.order_owners.is_empty()
                || !self.capital.settlement_due.is_empty())
            || d.product != Product::Spot
            || d.venue.as_str() != "binance"
            || d.spot_fees != SpotFeePolicy::Quote
            || grant.principal != "private-operator"
            || grant.account_liability != CapitalAccountLiability::AllocatedCapital
            || grant.desk_source.as_ref().is_none_or(|source| {
                source.account != d.account
                    || source.mode != d.mode
                    || source.quote != self.config.quote
            })
            || grant.principal_limit.raw() >= ACCOUNT_LIMIT_PLACEHOLDER_RAW
            || grant.principal_limit > self.config.capital.cap
            || grant
                .task_limits
                .values()
                .any(|task| task.max_principal > grant.principal_limit)
            || self.ledger.strategy(&desk).is_none()
            || self
                .personal_book
                .as_ref()
                .is_some_and(|owner| owner != &desk)
            || self.capital.allocation_for_strategy(&desk).is_some()
            || self.ledger.strategies().any(|(owner, _)| {
                owner != &desk && self.capital.allocation_for_strategy(owner).is_none()
            })
            || !self.desk_source_active() && !self.decisions.is_empty()
        {
            return Err(EconError::Conflict {
                what: "verified isolated spot desk origin required",
            });
        }
        Ok(())
    }

    // Personal admissions never create strategy decisions. A historical OMS
    // order on a book named desk-tickets still needs its own personal proof.
    // Check this join only on first authorization and snapshot restore.
    fn check_desk_history(&self) -> Result<()> {
        let conflict = || EconError::Conflict {
            what: "desk order is missing its matching personal admission",
        };
        let mut proven = BTreeSet::new();
        for approved in self.personal_requests.values().filter_map(|r| r.approved.as_ref()) {
            let id = approved.logical_order_id;
            if approved.strategy_instance.as_str() != DESK || self.capital.order_owner(&id).is_some() {
                return Err(conflict());
            }
            if self.pending_installs.contains(&id) {
                continue;
            }
            let order = self.order(&id).ok_or_else(conflict)?;
            // Compare immutable terms only. Fills and cancellations consume
            // the original reserve without changing the approval.
            if order.strategy != approved.strategy_instance
                || order.client_order_id != approved.client_order_id
                || order.auth_generation != approved.auth_generation
                || order.deadline_mono_ns != approved.deadline_mono_ns
                || order.buy_budget != approved.buy_budget
                || order.instrument != approved.instrument
                || order.product != approved.product
                || order.venue != approved.venue
                || order.side != approved.side
                || order.price != approved.price
                || order.qty != Cash::from(approved.qty)
                || order.native_order != approved.native_order
                || !proven.insert(id)
            {
                return Err(conflict());
            }
        }
        if self.orders.values().any(|o| o.strategy.as_str() == DESK && !proven.contains(&o.id)) {
            return Err(conflict());
        }
        Ok(())
    }

    /// Shared by the owner projection and the final Core posting check.
    /// This is a prerequisite, not permission to dispatch a command.
    pub fn desk_evidence_clear(&self) -> bool {
        !self.stopped
            && self.desk_risk_clear()
            && self.held_historical_input().is_none()
            && self.account_observations.unattributed_cost_count() == 0
            && self.pending_installs.is_empty()
            && self.ledger.suspense(&self.config.quote) == Cash::ZERO
            && !self.capital_domain_uncertain()
            && !self.has_unresolved_settlement()
    }

    pub(super) fn check_desk_command(&self, command: &CapitalCommand) -> Result<()> {
        let grant = match &command.action {
            CapitalAction::Authorize(g) => g,
            _ => self.capital_grant(command.grant_ref())?,
        };
        self.check_desk_origin(grant)?;
        if self.config.descriptor.mode == Mode::Live && !command.is_desk_principal_action() {
            return Err(EconError::Unsupported("Live desk authority covers principal only"));
        }
        if !self.desk_source_active() {
            self.check_desk_history()?;
        }
        if !matches!(command.action, CapitalAction::Revoke(_)) && !self.desk_evidence_clear() {
            return Err(EconError::Conflict {
                what: "desk funding requires explicit risk and cost clearance",
            });
        }
        if let CapitalAction::Authorize(next) = &command.action {
            if self.capital.grant().is_some_and(|current| {
                current.task_limits.iter().any(|(id, old)| {
                    !old.allow_additional_principal
                        && next
                            .task_limits
                            .get(id)
                            .is_some_and(|t| t.allow_additional_principal)
                })
            }) {
                return Err(EconError::Conflict {
                    what: "renewal cannot enable task re-funding",
                });
            }
        }
        if let CapitalAction::AddPrincipal { allocation_id, .. } = &command.action {
            let target = self.capital_allocation(allocation_id)?;
            self.require_capital_book_clear(&target.strategy, true)?;
            // A deficit can coexist with protected cash and no venue debt.
            // New principal cannot settle this separate accounting shortfall.
            if target.revolving.as_ref().is_none_or(|r| !r.deficit.is_zero()) {
                return Err(EconError::Conflict {
                    what: "desk deficit requires reconciliation before funding",
                });
            }
        }
        Ok(())
    }

    pub(in crate::core) fn stage_revolving_fill(
        &self,
        order: &OrderEntry,
        settlement: AppliedFillSettlement,
        flat_after_sale: bool,
    ) -> Result<Option<(String, RevolvingBook)>> {
        let Some(a) = self.capital.allocation_for_strategy(&order.strategy) else {
            return Ok(None);
        };
        let AppliedFillSettlement::Spot(fill) = settlement else {
            return Err(EconError::Unsupported("revolving book requires spot fill"));
        };
        // Sell P&L already includes the sell fee. Only a buy fee is separate.
        let delta = if order.side == Side::Buy {
            Cash::ZERO.checked_sub(fill.fee)?
        } else {
            fill.realized_pnl
        };
        let Some(mut r) = a.after_realization(delta)? else {
            return Err(EconError::Conflict { what: "missing revolving fill counters" });
        };
        // A final sale can exhaust the budget without any capital command.
        // Keep the original order history, but never revive this generation
        // when an operator later makes a new deposit.
        if flat_after_sale && r.loss == a.principal
            && r.used_reinvestment.checked_add(r.returned_reinvestment)? == a.reinvested_profit
        {
            r.closed_contract_generation = self.capital.contract(&order.strategy)
                .map_or(0, |c| c.generation);
        }
        Ok(Some((a.allocation_id.clone(), r)))
    }

    pub(super) fn verified_desk_principal(
        &self,
        a: &CapitalAllocation,
        free: Cash,
    ) -> Result<Cash> {
        let r = a
            .revolving
            .as_ref()
            .ok_or(EconError::Unsupported("desk book required"))?;
        let net = self.verified_capital_flat_net(a, free)?;
        if net > a.profit_high_water
            || !r.deficit.is_zero()
            || free != a.trading_limit()?.checked_add(r.protected_recovery)?
        {
            return Err(EconError::Conflict {
                what: "desk book needs settlement or liability review",
            });
        }
        a.managed_principal()
    }

    pub(super) fn stage_desk_return(
        &self,
        posting: &mut CapitalPosting,
        allocation_id: &str,
        amount: Cash,
        other: Cash,
        now_ms: u64,
    ) -> Result<()> {
        let mut a = self.capital_allocation(allocation_id)?.clone();
        let owner = &a.strategy;
        let desk = StrategyId::new(DESK)?;
        if !self.desk_source_active()
            || amount.is_negative()
            || other.is_negative()
            || !(amount.is_positive() || other.is_positive())
            || self.capital.active_contract(owner, now_ms).is_some()
        {
            return Err(EconError::Conflict {
                what: "positive desk return on inactive contract required",
            });
        }
        self.require_capital_book_clear(owner, true)?;
        let free = self.capital_book_cash(owner);
        let movable = self.verified_desk_principal(&a, free)?;
        // Non-principal cash is eligible only on complete exit, explicitly itemized.
        if amount > movable
            || other.is_positive() && (amount != movable || other != free.checked_sub(movable)?)
        {
            return Err(EconError::Conflict {
                what: "return exceeds proven principal or exit cash",
            });
        }
        let total = amount.checked_add(other)?;
        let available_reinvestment = a.available_reinvestment()?;
        let r = a.revolving.as_mut().expect("verified desk principal");
        if other.is_positive() {
            r.protected_recovery = Cash::ZERO;
            r.returned_reinvestment = r
                .returned_reinvestment
                .checked_add(available_reinvestment)?;
            r.other_returned = r.other_returned.checked_add(other)?;
        }
        r.returned = r.returned.checked_add(amount)?;
        r.closed_contract_generation = self.capital.contract(owner).map_or(0, |c| c.generation);
        a.principal = a.principal.checked_sub(amount)?;
        posting.charge = Some((
            a.task_id.clone(),
            self.capital.task_committed[&a.task_id].checked_sub(amount)?,
            self.capital.committed_principal.checked_sub(amount)?,
        ));
        posting.returned = Some((a.task_id.clone(), amount));
        posting
            .cash
            .strategy_cash
            .insert(owner.clone(), free.checked_sub(total)?);
        posting.cash.desk_cash = Some((
            desk.clone(),
            self.capital_book_cash(&desk).checked_add(total)?,
        ));
        posting.effect = Json::object()
            .set("returned_principal", cash_json(amount))
            .set("other_cash", cash_json(other));
        posting.update_allocation(a);
        Ok(())
    }

    pub(super) fn finish_desk_posting(&self, posting: &mut CapitalPosting) -> Result<()> {
        let grant = posting
            .grant
            .as_ref()
            .or(self.capital.grant())
            .expect("verified desk grant");
        let scope = grant.desk_source.as_ref().expect("verified desk scope");
        for a in posting.allocations.values_mut() {
            let new_strategy = self.capital.allocation_for_strategy(&a.strategy).is_none();
            if !scope.allows(&a.task_id, &a.strategy)
                || new_strategy
                    && self.capital.task_committed.contains_key(&a.task_id)
                    && !scope.rotation_tasks.contains(&a.task_id)
            {
                return Err(EconError::Conflict {
                    what: "strategy outside approved task scope",
                });
            }
            let close = a.revolving.is_some() && (a.trading_limit()?.is_zero()
                || self.capital_allocation(&a.allocation_id)?.trading_limit()?.is_zero());
            let r = a.revolving.get_or_insert_with(Default::default);
            if close {
                r.closed_contract_generation = self
                    .capital
                    .contract(&a.strategy)
                    .map_or(0, |c| c.generation);
            }
        }
        let mut credits = Vec::new();
        for (owner, next) in posting
            .cash
            .strategy_cash
            .iter()
            .chain(posting.cash.desk_cash.as_ref().map(|(id, cash)| (id, cash)))
        {
            let delta = next.checked_sub(self.capital_book_cash(owner))?;
            if delta.is_positive() {
                if let Some(book) = self.ledger.strategy(owner) {
                    book.assets
                        .balance(&self.config.quote)
                        .reserved
                        .checked_add(delta)?;
                }
                posting.credits.insert(owner.clone(), delta);
                credits.push(
                    Json::object()
                        .set("book", Json::str(owner.as_str()))
                        .set("amount", cash_json(delta)),
                );
            }
        }
        let mut effect = std::mem::replace(&mut posting.effect, Json::Null)
            .set("source_book", Json::str(DESK))
            .set("credits", Json::array(credits));
        let flows = posting
            .allocations
            .values()
            .map(|a| Ok((a.strategy.as_str().to_owned(), cash_json(a.net_inflow()?))))
            .collect::<Result<BTreeMap<_, _>>>()?;
        effect = effect.set("net_inflow_by_strategy", Json::Object(flows));
        if let Some((task, used, committed)) = &posting.charge {
            effect = effect
                .set("task_id", Json::str(task))
                .set("task_committed", cash_json(*used))
                .set("committed_principal", cash_json(*committed));
        }
        if let Some((_, next)) = &posting.cash.desk_cash {
            effect = effect.set("desk_free_after_ack", cash_json(*next));
        }
        posting.effect = effect;
        Ok(())
    }

    pub(super) fn check_desk_state(&self) -> Result<()> {
        let grant = self.capital.grant().expect("grant checked");
        if let Some(scope) = &grant.desk_source {
            self.check_desk_origin(grant)?;
            self.check_desk_history()?;
            if self
                .decisions
                .values()
                .any(|d| d.strategy.as_ref().is_some_and(|id| id.as_str() == DESK))
            {
                return Err(EconError::Conflict {
                    what: "strategy cannot own the desk",
                });
            }
            let mut split_in = Cash::ZERO;
            let mut split_out = Cash::ZERO;
            for a in self.capital.allocations() {
                if self.config.descriptor.mode == Mode::Live && (a.profit_policy.is_some()
                    || a.bound_instrument.is_some() || a.settlement_sequence != 0)
                {
                    return Err(EconError::Conflict { what: "unexpected Live desk strategy state" });
                }
                let r = a
                    .revolving
                    .as_ref()
                    .ok_or(EconError::Unsupported("missing revolving counters"))?;
                let s = a
                    .principal_sources
                    .as_ref()
                    .ok_or(EconError::Unsupported("missing principal provenance"))?;
                let book = self
                    .ledger
                    .strategy(&a.strategy)
                    .ok_or(EconError::Unsupported("missing desk allocation"))?;
                split_in = split_in.checked_add(s.split_in)?;
                split_out = split_out.checked_add(s.split_out)?;
                let buy_fees = self
                    .orders
                    .indexed_buy_fees(&a.strategy)
                    .ok_or(EconError::Unsupported("missing buy fee basis"))?;
                // Include held order/ACK credits and FIFO cost so an open book can
                // be verified without confusing a reservation with a loss.
                let (free, deployed) = self.capital_book_amounts(&a.strategy)?;
                let cash_net = free
                    .checked_add(deployed)?
                    .checked_sub(book.assets.balance(&self.config.quote).settlement_due)?
                    .checked_add(a.retained_profit)?
                    .checked_sub(a.net_inflow()?)?;
                let protected_net = r
                    .protected_recovery
                    .checked_add(r.other_returned)?
                    .checked_sub(r.returned_reinvestment)?
                    .checked_sub(r.loss)?
                    .checked_sub(r.used_reinvestment)?
                    .checked_sub(r.deficit)?;
                if !scope.allows(&a.task_id, &a.strategy)
                    || !self.capital.task_commitment_covered(&a.task_id)
                    || a.managed_principal()?.is_negative()
                    || a.available_reinvestment()?.is_negative()
                    || r.net != cash_net
                    || r.net != book.realized_pnl.checked_sub(buy_fees)?
                    || r.net.min(a.profit_high_water)
                        != a.profit_high_water.checked_add(protected_net)?
                    || r.closed_contract_generation
                        > self
                            .capital
                            .contract(&a.strategy)
                            .map_or(0, |c| c.generation)
                {
                    return Err(EconError::Conflict {
                        what: "revolving principal or realized profit counters disagree",
                    });
                }
            }
            if split_in != split_out {
                return Err(EconError::Conflict {
                    what: "unmatched revolving split",
                });
            }
        } else if self.capital.allocations().any(|a| a.revolving.is_some()) {
            return Err(EconError::Conflict {
                what: "legacy grant has revolving counters",
            });
        }
        Ok(())
    }

    /// Proves a settled zero-equity segment. Protection history and Q remain intact.
    pub fn verified_revolving_exit(&self, owner: &StrategyId) -> Result<bool> {
        Ok(self.verified_revolving_cash(owner)? && self.capital_book_cash(owner).is_zero())
    }

    /// Includes a proven re-funding after the previous segment was closed.
    pub fn verified_revolving_cash(&self, owner: &StrategyId) -> Result<bool> {
        let Some(a) = self.capital.allocation_for_strategy(owner) else {
            return Ok(false);
        };
        let Some(r) = &a.revolving else {
            return Ok(false);
        };
        let Some(s) = &a.principal_sources else {
            return Ok(false);
        };
        if self.capital.pending.is_some()
            || self.capital_domain_uncertain()
            || self.has_unresolved_settlement()
            || !a.retained_profit.is_zero()
            || !(r.returned.is_positive() || s.split_out.is_positive() || r.loss.is_positive())
        {
            return Ok(false);
        }
        self.require_capital_book_clear(owner, true)?;
        let free = self.capital_book_cash(owner);
        self.verified_desk_principal(a, free)?;
        Ok(true)
    }
}
