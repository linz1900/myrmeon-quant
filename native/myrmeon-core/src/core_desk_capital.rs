//! Desk-sourced postings share the existing owner, staged balances, Journal and ACK.
//! Trading additionally requires a separate, exact continuous contract.
use super::*;
use crate::capital::{RevolvingBook, DESK};

impl EconomicCore {
    pub(in crate::core) fn desk_source_active(&self) -> bool {
        self.capital
            .grant()
            .is_some_and(|g| g.desk_source.is_some())
    }

    pub fn desk_instrument_allowed(&self, grant: &CapitalGrant, id: &InstrumentId) -> bool {
        let domain = &self.config.descriptor;
        grant.instruments.contains(id)
            && (id == &domain.instrument
                || domain.product == Product::Spot
                    && matches!(domain.mode, Mode::LiveControlled | Mode::Live)
                    && domain.venue.as_str() == "binance"
                    && self.additional_spot_bases.get(id).is_some_and(|base| {
                        base != &self.config.base && base != &self.config.quote
                            && self.additional_spot_bases.values().filter(|v| *v == base).count() == 1
                    })
                || domain.product == Product::PredictionClaim && self.personal_markets.contains_key(id))
    }

    pub(super) fn check_desk_origin(&self, grant: &CapitalGrant) -> Result<()> {
        let d = &self.config.descriptor;
        let desk = StrategyId::new(DESK)?;
        if !matches!(d.mode, Mode::Paper | Mode::LiveControlled | Mode::Live)
            || d.mode == Mode::Live && !self.capital.executions.is_empty()
            || d.spot_fees != SpotFeePolicy::Quote
            || grant.principal != "private-operator"
            || grant.account_liability != CapitalAccountLiability::AllocatedCapital
            || grant.desk_source.as_ref().is_none_or(|source| {
                !source.matches_account(d.mode, d.venue.as_str(), d.product, d.account.as_str(), self.config.quote.as_str())
            })
            || grant.validate_new_principal_limits(self.config.capital.cap).is_err()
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
                what: "verified isolated settlement desk origin required",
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
            && !self.has_pending_prediction_redemptions()
            && !self.has_unresolved_settlement()
    }

    /// Confirmed orders can survive several handoffs. Resolve their original
    /// owner, including when the intervening contract used a different ID.
    pub(super) fn desk_contract_id_held(&self, contract: &CapitalContract) -> bool {
        self.recovery_obligations().any(|order| {
            order.strategy == contract.strategy && self.capital.order_owner(&order.id)
                .is_none_or(|bound| bound.contract_id == contract.contract_id)
        })
    }

    pub(super) fn check_desk_command(&self, command: &CapitalCommand) -> Result<()> {
        let grant = match &command.action {
            CapitalAction::Authorize(g) => g,
            _ => self.capital_grant(command.grant_ref())?,
        };
        self.check_desk_origin(grant)?;
        let live = self.config.descriptor.mode == Mode::Live;
        if let CapitalAction::ActivateContract { contract, .. } = &command.action {
            if live || contract.definition.get("desk_limits_v2").is_some() {
                let cap = contract.desk_order_cap()?;
                let id = InstrumentId::new(contract.definition.str_field("instrument")?)?;
                if !self.desk_instrument_allowed(grant, &id)
                    || !self.capital.desk_contract_book_ready(contract)
                    || cap > self.config.limits.max_order_notional || cap < self.config.limits.min_order_notional
                    || cap > self.config.limits.max_in_flight_notional
                {
                    return Err(EconError::Unsupported("desk contract outside stable book or risk limits"));
                }
            }
        } else if live && !command.is_desk_principal_action() {
            return Err(EconError::Unsupported("Live desk action unavailable"));
        }
        if !self.desk_source_active() {
            self.check_desk_history()?;
        }
        if !matches!(command.action, CapitalAction::Revoke(_)) && !self.desk_evidence_clear() {
            return Err(EconError::Conflict {
                what: "desk funding requires explicit risk and cost clearance",
            });
        }
        if let CapitalAction::AddPrincipal { allocation_id, .. } = &command.action {
            let target = self.capital_allocation(allocation_id)?;
            self.require_book_settlement(&target.strategy, true, self.capital.first_inventory_funding(target))?;
            // A funding command cannot settle an existing liability.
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
        // Prediction and spot use the same FIFO cash settlement.
        let Some(a) = self.capital.allocation_for_strategy(&order.strategy) else {
            return Ok(None);
        };
        let AppliedFillSettlement::Spot(fill) = settlement else {
            return Err(EconError::Unsupported("revolving book requires a cash-settled fill"));
        };
        // Purchases debit cash now. Recognize their fee against principal
        // only when the matching FIFO quantity is sold or redeemed.
        if order.side == Side::Buy {
            return Ok(None);
        }
        let delta = fill.realized_pnl.checked_sub(fill.realized_entry_fee)?;
        self.stage_revolving_realization(a, delta, flat_after_sale).map(Some)
    }

    pub(in crate::core) fn stage_revolving_realization(
        &self, a: &CapitalAllocation, delta: Cash, flat: bool,
    ) -> Result<(String, RevolvingBook)> {
        let Some(mut r) = a.after_realization(delta)? else {
            return Err(EconError::Conflict { what: "missing revolving fill counters" });
        };
        // A final sale can exhaust the budget without any capital command.
        // Keep the original order history, but never revive this generation
        // when an operator later makes a new deposit.
        if flat && !r.account_free && !a.net_inflow()?.checked_add(r.net)?.is_positive() {
            r.closed_contract_generation = self.capital.contract(&a.strategy)
                .map_or(0, |c| c.generation);
        }
        Ok((a.allocation_id.clone(), r))
    }

    pub(super) fn verified_desk_principal(
        &self,
        a: &CapitalAllocation,
        free: Cash,
    ) -> Result<()> {
        let r = a
            .revolving
            .as_ref()
            .ok_or(EconError::Unsupported("desk book required"))?;
        self.verified_capital_flat_net(a, free)?;
        if !r.deficit.is_zero() || free.is_negative() || a.managed_principal()?.is_negative() {
            return Err(EconError::Conflict {
                what: "desk book cash or liability mismatch",
            });
        }
        Ok(())
    }

    /// The signed split preview and the posting use exactly the same cash proof.
    pub fn reviewed_desk_return(&self, id: &str, total: Cash) -> Result<(Cash, Cash)> {
        if self.capital.pending.is_some() || self.capital_domain_uncertain()
            || self.has_unresolved_settlement() || self.has_pending_prediction_redemptions()
        {
            return Err(EconError::Conflict { what: "desk return requires settled evidence" });
        }
        let a = self.capital_allocation(id)?;
        self.require_capital_book_clear(&a.strategy, true)?;
        let free = self.capital_book_cash(&a.strategy);
        self.verified_desk_principal(a, free)?;
        a.settled_return_parts(total, free)
    }

    pub(super) fn stage_transferred_basis_out(
        a: &mut CapitalAllocation, posting: &mut CapitalPosting, other: Cash,
    ) -> Result<()> {
        let basis = other.checked_sub(a.surplus()?)?.max(Cash::ZERO);
        if basis.is_positive() {
            let r = a.revolving.as_mut().expect("settled desk cash");
            r.transferred_basis_out = r.transferred_basis_out.checked_add(basis)?;
            posting.effect = std::mem::replace(&mut posting.effect, Json::Null)
                .set("basis_source_allocation", Json::str(&a.allocation_id))
                .set("transferred_basis_out", cash_json(basis));
        }
        Ok(())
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
        let owner = a.strategy.clone();
        let desk = StrategyId::new(DESK)?;
        if !self.desk_source_active()
            || amount.is_negative()
            || other.is_negative()
            || !(amount.is_positive() || other.is_positive())
            || self.capital.active_contract(&owner, now_ms).is_some()
        {
            return Err(EconError::Conflict {
                what: "positive desk return on inactive contract required",
            });
        }
        let free = self.capital_book_cash(&owner);
        let total = amount.checked_add(other)?;
        if self.reviewed_desk_return(allocation_id, total)? != (amount, other) {
            return Err(EconError::Conflict {
                what: "desk return must exhaust non-principal cash first",
            });
        }
        posting.effect = Json::object()
            .set("task_id", Json::str(&a.task_id))
            .set("returned_principal", cash_json(amount))
            .set("other_cash", cash_json(other));
        Self::stage_transferred_basis_out(&mut a, posting, other)?;
        let r = a.revolving.as_mut().expect("verified desk principal");
        r.other_returned = r.other_returned.checked_add(other)?;
        r.returned = r.returned.checked_add(amount)?;
        a.principal = a.principal.checked_sub(amount)?;
        if let Some(committed) = self.capital.committed_task_principal(&a.task_id) {
            posting.charge = Some((
                a.task_id.clone(),
                committed.checked_sub(amount)?,
                self.capital.committed_principal.checked_sub(amount)?,
            ));
        } else if !amount.is_zero() {
            return Err(EconError::Conflict { what: "missing principal history" });
        }
        posting.returned = Some((a.task_id.clone(), amount));
        posting
            .cash
            .strategy_cash
            .insert(owner.clone(), free.checked_sub(total)?);
        posting.cash.desk_cash = Some((
            desk.clone(),
            self.capital_book_cash(&desk).checked_add(total)?,
        ));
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
            // A transfer of inventory or a new account attribution book
            // consumes no principal budget and cannot recycle a prior draw.
            let transferred_destination = posting
                .position
                .as_ref()
                .is_some_and(|p| p.record.destination_strategy == a.strategy);
            if !scope.allows(&a.task_id, &a.strategy)
                || new_strategy && !transferred_destination
                    && !a.revolving.as_ref().is_some_and(|r| r.account_free)
                    && self.capital.task_committed.contains_key(&a.task_id)
                    && posting.position.is_none()
                    && !scope.rotation_tasks.contains(&a.task_id)
            {
                return Err(EconError::Conflict {
                    what: "strategy outside approved task scope",
                });
            }
            // Funding cannot extend a prior contract, even for a profit-only
            // transfer that leaves the principal amount unchanged.
            let r = a.revolving.get_or_insert_with(Default::default);
            if !new_strategy && posting.cash.strategy_cash.contains_key(&a.strategy) {
                if let Some(c) = self.capital.contract(&a.strategy) {
                    r.closed_contract_generation = r.closed_contract_generation.max(c.generation);
                }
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

    /// Restore only. A mutable lot must still refer to its own original buy
    /// and use that fill's delivered quantity and fee for future partial sales.
    fn checked_open_entry_fees(
        &self, owner: &StrategyId, book: &crate::ledger::StrategyBook,
    ) -> Result<Cash> {
        let mismatch = || EconError::Conflict { what: "desk FIFO lot or entry fee lacks buy evidence" };
        let mut parts = BTreeMap::new();
        let mut total = Cash::ZERO;
        for lot in &book.lots {
            let key = lot.fill_ref.ok_or_else(mismatch)?;
            let order = self.fill_index.get(&key).and_then(|id| self.order(id)).ok_or_else(mismatch)?;
            let fill = self.lot_fill(order, key, &mut parts).ok_or_else(mismatch)?;
            let base_fee = if fill.fee_asset == lot.asset { fill.fee } else { Cash::ZERO };
            let quote_fee = if fill.fee_asset == self.config.quote { self.effective_fill_fee(order, fill) } else { Cash::ZERO };
            let delivered = fill.qty.checked_sub(base_fee)?;
            if order.side != Side::Buy
                || self.instrument_base(&order.instrument) != Some(&lot.asset)
                || lot.qty > lot.delivered || lot.delivered > delivered || lot.entry_fee > quote_fee
            {
                return Err(mismatch());
            }
            // An untouched original-buy lot keeps the exact delivery and fee
            // evidence. A transferred fragment must be reachable from the
            // original buyer through replayable transfer records.
            if &order.strategy == owner && lot.delivered == delivered {
                if quote_fee != lot.entry_fee {
                    return Err(mismatch());
                }
            } else if !self.position_transfer_holds(owner, key) {
                return Err(mismatch());
            }
            total = total.checked_add(lot.open_entry_fee()?)?;
        }
        Ok(total)
    }

    pub(in crate::core) fn position_transfer_holds(&self, owner: &StrategyId, key: Digest) -> bool {
        self.capital.transferred_fills.get(owner).is_some_and(|fills| fills.contains(&key))
    }

    /// Restore only. Track the remaining upper bound for each (fill, owner).
    /// Sales and redemptions may have consumed part of it. A previous holder
    /// cannot spend the same fragment again after passing it to another book.
    fn check_position_transfer_evidence(&self) -> Result<()> {
        #[derive(Default)]
        struct Basis {
            qty: Cash,
            cost: Cash,
            fee: Cash,
        }
        let conflict = || EconError::Conflict {
            what: "position transfer evidence disagrees with original buy fills",
        };
        let count = self.capital.receipts.values()
            .filter(|receipt| receipt.effect.get("position_transfer").is_some()).count();
        if count != self.capital.position_transfers.len() {
            return Err(conflict());
        }
        if count == 0 {
            return Ok(());
        }
        if !self.desk_source_active() {
            return Err(conflict());
        }
        let mut parts = BTreeMap::new();
        let mut balances = BTreeMap::<(Digest, StrategyId), Basis>::new();
        let mut initialized = BTreeSet::new();
        let mut debit = |key: Digest, owner: &StrategyId, asset: &AssetId, time: i64,
                         qty: Cash, cost: Cash, fee: Cash, to: Option<&PositionTransferRecord>| -> Result<()> {
            let order = self.fill_index.get(&key).and_then(|id| self.order(id)).ok_or_else(conflict)?;
            let fill = self.lot_fill(order, key, &mut parts).ok_or_else(conflict)?;
            if order.side != Side::Buy || self.instrument_base(&order.instrument) != Some(asset)
                || fill.at_ns != time || to.is_some_and(|record| record.instrument != order.instrument)
            {
                return Err(conflict());
            }
            if initialized.insert(key) {
                let base_fee = if fill.fee_asset == *asset { fill.fee } else { Cash::ZERO };
                let fee = if fill.fee_asset == self.config.quote {
                    self.effective_fill_fee(order, fill)
                } else { Cash::ZERO };
                let cost = match fill.gross_quote {
                    Some(value) => value,
                    None => fill.price.mul_qty_ceil(fill.qty.to_qty()?)?,
                };
                balances.insert((key, order.strategy.clone()), Basis {
                    qty: fill.qty.checked_sub(base_fee)?, cost, fee,
                });
            }
            let source = balances.get_mut(&(key, owner.clone())).ok_or_else(conflict)?;
            source.qty = source.qty.checked_sub(qty)?;
            source.cost = source.cost.checked_sub(cost)?;
            source.fee = source.fee.checked_sub(fee)?;
            if source.qty.is_negative() || source.cost.is_negative() || source.fee.is_negative()
                || source.qty.is_zero() && (!source.cost.is_zero() || !source.fee.is_zero())
            {
                return Err(conflict());
            }
            if let Some(record) = to {
                let dest = balances.entry((key, record.destination_strategy.clone())).or_default();
                dest.qty = dest.qty.checked_add(qty)?;
                dest.cost = dest.cost.checked_add(cost)?;
                dest.fee = dest.fee.checked_add(fee)?;
            }
            Ok(())
        };
        let mut prior = 0;
        for record in &self.capital.position_transfers {
            let receipt = self.capital.receipt(&record.command_id).ok_or_else(conflict)?;
            if receipt.sequence <= prior
                || receipt.effect.get("position_transfer") != Some(&record.receipt_effect()?)
            {
                return Err(conflict());
            }
            if record.destination_strategy.as_str() == DESK {
                self.check_position_exit_receipt(record, receipt)?;
            } else {
                let destination = self.capital.allocation(&record.destination_allocation_id).ok_or_else(conflict)?;
                if receipt.effect.get("exit_position").is_some()
                    || destination.strategy != record.destination_strategy
                    || destination.task_id != record.task_id || destination.revolving.is_none()
                {
                    return Err(conflict());
                }
            }
            prior = receipt.sequence;
            for source in &record.sources {
                if source.legs.is_empty() || source.source_strategy == record.destination_strategy
                    || source.source_strategy.as_str() != DESK
                        && self.capital.allocation_for_strategy(&source.source_strategy).is_none_or(|a| {
                            a.task_id != record.task_id || a.revolving.is_none()
                        })
                {
                    return Err(conflict());
                }
                for leg in &source.legs {
                    debit(leg.fill_ref, &source.source_strategy, &record.asset, leg.at_ns,
                          leg.quantity, leg.cost, leg.entry_fee, Some(record))?;
                }
            }
        }
        self.check_pending_position_transfer(prior)?;
        for (owner, book) in self.ledger.strategies() {
            for lot in &book.lots {
                let Some(key) = lot.fill_ref else {
                    // Only allocate_inventory creates unkeyed opening lots.
                    // Even a partial sale preserves their zero time and fee.
                    if self.config.descriptor.product == Product::Spot
                        && (lot.at_ns != 0 || !lot.entry_fee.is_zero())
                    {
                        return Err(conflict());
                    }
                    continue;
                };
                debit(key, owner, &lot.asset, lot.at_ns, lot.qty, lot.cost, lot.open_entry_fee()?, None)?;
            }
        }
        // A Spot transfer can leave inventory on the personal desk after
        // revocation. An unkeyed opening lot cannot replace that evidence.
        // Outside the keyed lots, only actual sales by the same book on the
        // same instrument can account for a missing purchase quantity.
        if self.config.descriptor.product == Product::Spot {
            let mut missing = BTreeMap::<(StrategyId, InstrumentId), Cash>::new();
            for ((key, owner), basis) in balances {
                if basis.qty.is_zero() {
                    continue;
                }
                let order = self.fill_index.get(&key).and_then(|id| self.order(id)).ok_or_else(conflict)?;
                let qty = missing.entry((owner, order.instrument.clone())).or_default();
                *qty = qty.checked_add(basis.qty)?;
            }
            if !missing.is_empty() {
                for order in self.orders.values() {
                    let Some(qty) = missing.get_mut(&(order.strategy.clone(), order.instrument.clone())) else {
                        continue;
                    };
                    let base = self.instrument_base(&order.instrument).ok_or_else(conflict)?;
                    for fill in &order.fills {
                        // Match the posted inventory delta, including a
                        // native fee taken in the traded asset.
                        let fee = if &fill.fee_asset == base { fill.fee } else { Cash::ZERO };
                        if order.side == Side::Sell {
                            *qty = qty.checked_sub(fill.qty.checked_add(fee)?)?;
                        } else {
                            // Entirely consumed buys absent from the open
                            // lots already used part of this sale capacity.
                            let key = crate::ids::NativeFillKey {
                                venue: order.venue.clone(),
                                account: self.config.descriptor.account.clone(),
                                instrument: order.instrument.clone(),
                                native_trade_id: fill.native_trade_id.clone(),
                            }.digest();
                            if !initialized.contains(&key) {
                                *qty = qty.checked_add(fill.qty.checked_sub(fee)?)?;
                            }
                        }
                    }
                }
                if missing.values().any(|qty| qty.is_positive()) {
                    return Err(conflict());
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_desk_state(&self) -> Result<()> {
        let grant = self.capital.grant().expect("grant checked");
        self.check_position_transfer_evidence()?;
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
            // Each task must conserve principal and non-principal transfers
            // independently. Offsetting mistakes in different tasks cannot net.
            let mut splits: BTreeMap<&str, (Cash, Cash)> = BTreeMap::new();
            let mut refunded_basis = BTreeMap::<&str, Cash>::new();
            for receipt in self.capital.receipts.values() {
                if receipt.effect.get("transferred_basis_out").is_some() {
                    let id = receipt.effect.str_field("basis_source_allocation")?;
                    let value = Cash::parse(receipt.effect.str_field("transferred_basis_out")?)?;
                    if !value.is_positive() || self.capital.allocation(id).is_none() {
                        return Err(EconError::Conflict { what: "invalid transferred basis receipt" });
                    }
                    let total = refunded_basis.entry(id).or_default();
                    *total = total.checked_add(value)?;
                }
            }
            for a in self.capital.allocations() {
                if self.config.descriptor.mode == Mode::Live {
                    let route = self.capital.contract(&a.strategy).map(|contract| {
                        contract.desk_order_cap()?;
                        contract.definition.str_field("instrument")
                    }).transpose()?;
                    let route = route.or_else(|| self.capital.position_transfers.iter().rev()
                        .find(|record| record.destination_allocation_id == a.allocation_id)
                        .map(|record| record.instrument.as_str()));
                    if a.bound_instrument.as_ref().map(InstrumentId::as_str) != route
                        || a.bound_instrument.as_ref().is_some_and(|id| !self.desk_instrument_allowed(grant, id))
                    {
                        return Err(EconError::Conflict { what: "unexpected Live desk strategy state" });
                    }
                }
                let r = a
                    .revolving
                    .as_ref()
                    .ok_or(EconError::Unsupported("missing revolving counters"))?;
                let s = &a.principal_sources;
                let book = self
                    .ledger
                    .strategy(&a.strategy)
                    .ok_or(EconError::Unsupported("missing desk allocation"))?;
                let (principal, other) = splits.entry(&a.task_id).or_default();
                *principal = principal.checked_add(s.split_in.checked_sub(s.split_out)?)?;
                *other = other.checked_add(r.other_in.checked_sub(r.other_out)?)?;
                let buy_fees = self
                    .orders
                    .indexed_buy_fees(&a.strategy)
                    .ok_or(EconError::Unsupported("missing buy fee basis"))?;
                let open_fees = self.checked_open_entry_fees(&a.strategy, book)?;
                let flows = self.capital.position_transfer_flows(&a.strategy)?;
                // Include held order/ACK credits and FIFO cost so an open book can
                // be verified without confusing a reservation with a loss.
                let (free, deployed) = self.capital_book_amounts(&a.strategy)?;
                let cash_net = free.checked_sub(self.shared_flow(&a.strategy))?
                    .checked_add(deployed)?
                    .checked_sub(book.assets.balance(&self.config.quote).settlement_due)?
                    .checked_sub(a.net_inflow()?)?;
                // Transferred-in lots carry their original cost and fee basis
                // without cash. These adjustments conserve both books and
                // never create profit, fee, cash or spending capacity.
                let fee_budget = buy_fees
                    .checked_add(flows.fee_in)?
                    .checked_sub(flows.fee_out)?;
                let witnessed_net = cash_net
                    .checked_add(open_fees)?
                    .checked_sub(flows.cost_in)?
                    .checked_add(flows.cost_out)?
                    .checked_sub(flows.fee_in)?
                    .checked_add(flows.fee_out)?;
                let witnessed_cash = book
                    .realized_pnl
                    .checked_sub(buy_fees)?
                    .checked_add(flows.cost_in)?
                    .checked_sub(flows.cost_out)?;
                let account_task = self.capital.contract(&a.strategy).and_then(CapitalContract::account_task);
                if !scope.allows(&a.task_id, &a.strategy)
                    || r.account_free != account_task.is_some()
                    || account_task.is_some_and(|task| task != a.task_id
                        || a.allow_additional_principal || *s != CapitalPrincipalSources::default()
                        || !r.returned.is_zero() || !r.other_in.is_zero())
                    || !self.capital.task_commitment_covered(&a.task_id)
                    || a.managed_principal()?.is_negative()
                    || r.transferred_basis_out != refunded_basis.get(a.allocation_id.as_str()).copied().unwrap_or_default()
                    || r.transferred_basis_out > flows.cost_in.checked_add(flows.fee_in)?
                    || r.transferred_basis_out > r.other_out.checked_add(r.other_returned)?
                    || open_fees > fee_budget
                    || r.net != witnessed_net
                    || cash_net != witnessed_cash
                    || (r.loss, r.deficit) != r.loss_and_deficit(a.principal)?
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
            if splits.values().any(|(p, other)| !p.is_zero() || !other.is_zero()) {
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
        let s = &a.principal_sources;
        if self.capital.pending.is_some()
            || self.capital_domain_uncertain()
            || self.has_unresolved_settlement()
            || !(r.returned.is_positive() || r.other_returned.is_positive()
                || r.other_out.is_positive() || s.split_out.is_positive()
                || r.loss.is_positive() || r.other_in.is_positive()
                || self.capital.transfer_flows.contains_key(owner))
        {
            return Ok(false);
        }
        self.require_capital_book_clear(owner, true)?;
        let free = self.capital_book_cash(owner);
        self.verified_desk_principal(a, free)?;
        Ok(true)
    }
}
