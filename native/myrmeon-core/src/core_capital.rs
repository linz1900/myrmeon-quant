//! Management runs on the same sequence as orders, fills and account evidence.
use super::*;
use crate::capital::{
    cash_json, field, CapitalAccountLiability, CapitalAction, CapitalAllocation, CapitalAllocationSpec, CapitalCommand,
    CapitalContract, CapitalGrant, CapitalGrantRef, CapitalOrderOwnership, CapitalPrincipalSources,
    CapitalReceipt, CapitalState, CapitalSubmission, PendingCapital, PositionTransferLeg,
    PositionTransferRecord, PositionTransferSourceRecord, RevolvingBook,
};
use crate::ledger::{CapitalCashPosting, Lot};
use std::collections::{BTreeMap, BTreeSet};

#[path = "core_desk_capital.rs"]
mod desk;

const GRANT_EXPIRY: &str = "myrmeon-grant-expired/1";
const DESK_EXPIRY: &str = "myrmeon-desk-contract-expired/1";
const SCHEMA: &str = "myrmeon-capital-management/6";

struct CapitalPosting {
    market: Option<(InstrumentId, AssetId, Json)>,
    grant: Option<CapitalGrant>,
    charge: Option<(String, Cash, Cash)>,
    allocations: BTreeMap<String, CapitalAllocation>,
    contract: Option<(CapitalGrantRef, CapitalContract)>,
    cash: CapitalCashPosting,
    credits: BTreeMap<StrategyId, Cash>,
    returned: Option<(String, Cash)>,
    effect: Json,
    affected: BTreeSet<StrategyId>,
    all_managed: bool,
    position: Option<PositionPosting>,
}

/// Fully staged FIFO slices for one transfer posting. The ledger and the
/// durable provenance record are installed together by `commit_capital`.
struct PositionPosting {
    lots: BTreeMap<StrategyId, Vec<Lot>>,
    record: PositionTransferRecord,
    flows: BTreeMap<StrategyId, crate::capital::PositionTransferFlows>,
}

impl CapitalGrant {
    /// Admission policy for a new grant or principal increase.
    pub fn validate_new_principal_limits(&self, account_cap: Cash) -> Result<()> {
        if self.principal_limit.raw() >= crate::core::ACCOUNT_LIMIT_PLACEHOLDER_RAW
            || self.principal_limit > account_cap
            || self.task_limits.values().any(|task| task.max_principal > self.principal_limit)
        {
            return Err(EconError::Conflict { what: "finite grant and task limits within account policy required" });
        }
        Ok(())
    }
}

impl EconomicCore {
    pub fn capital(&self) -> &CapitalState {
        &self.capital
    }

    pub fn pending_capital_receipt(&self) -> Option<&CapitalReceipt> {
        self.capital.pending_receipt()
    }

    pub fn capital_domain_uncertain(&self) -> bool {
        self.account_observations.unresolved()
            || !self.pending_fills.is_empty()
            || self.orders.has_unknown()
            || self.orders.discrepancy_orders().next().is_some()
    }

    pub fn capital_command_receipt(
        &self,
        command: &CapitalCommand,
    ) -> Result<Option<CapitalSubmission>> {
        let Some(receipt) = self.capital.receipt(&command.command_id) else {
            return Ok(None);
        };
        if receipt.command_digest != Digest::of_json(&command.to_json()) {
            return Err(EconError::DuplicateConflict {
                key: command.command_id.clone(),
            });
        }
        let pending = self
            .capital
            .pending_receipt()
            .is_some_and(|pending| pending == receipt);
        Ok(Some(if pending {
            CapitalSubmission::Pending(receipt.clone())
        } else {
            CapitalSubmission::Durable(receipt.clone())
        }))
    }

    // Preflight, posting and replay use the same authority time and prior state.
    // Returning an existing receipt never stages another posting.
    fn validate_new_principal_limits(&self, command: &CapitalCommand, now_ms: u64) -> Result<()> {
        let grant = match &command.action {
            CapitalAction::Split { source_allocation_id, allocations, .. } => {
                let a = self.capital_allocation(source_allocation_id)?;
                if a.revolving.is_some() && self.capital.active_contract(&a.strategy, now_ms).is_some()
                {
                    return Err(EconError::Conflict { what: "active desk contract cannot split principal" });
                }
                let total = allocations.iter().try_fold(Cash::ZERO, |sum, leg| sum.checked_add(leg.amount))?;
                if a.revolving.is_none() {
                    let (free, deployed) = self.capital_book_amounts(&a.strategy)?;
                    // A loss can leave less cash than principal. Emptying that cash
                    // without a verified closing flow strands the valuation scope.
                    if free == total && (deployed.is_zero() || total == a.principal) {
                        self.require_capital_book_clear(&a.strategy, true)?;
                        if total != a.principal || !self.verified_principal_cash(a)? {
                            return Err(EconError::Conflict { what: "full split requires verified principal and settlement" });
                        }
                    }
                }
                return Ok(());
            }
            CapitalAction::Authorize(grant) => {
                if let Some(current) = self.capital.grant().filter(|g| g.desk_source.is_some()) {
                    if self.capital.grant_expired() {
                        current.validate_expired_renewal(grant)?;
                    } else {
                        current.validate_renewal(grant)?;
                    }
                    if self.capital.grant_expired() && grant.expires_at_ms <= current.expires_at_ms {
                        return Err(EconError::Conflict { what: "expired grant requires a new term" });
                    }
                }
                // Live approvals persist independently of dispatch. An old
                // review cannot prove fresh consent after revocation. Paper
                // has no such approval store and uses direct operator grants.
                if matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
                    && self.capital.grant().is_some_and(|previous| previous.revoked)
                {
                    return Err(EconError::Conflict { what: "revoked grant cannot be renewed" });
                }
                grant
            }
            CapitalAction::ActivateContract { contract, .. } => {
                if self.desk_source_active() && self.capital.active_contract(&contract.strategy, now_ms).is_some() {
                    return Err(EconError::Conflict { what: "active desk contract cannot be replaced" });
                }
                return Ok(());
            }
            CapitalAction::AddPrincipal { allocation_id, .. } => {
                let a = self.capital_allocation(allocation_id)?;
                // A running desk contract cannot inherit a higher spending limit.
                if a.revolving.is_some() && self.capital.active_contract(&a.strategy, now_ms).is_some() {
                    return Err(EconError::Conflict { what: "active desk contract cannot increase principal" });
                }
                self.capital_grant(command.grant_ref())?
            }
            CapitalAction::Allocate { .. } => self.capital_grant(command.grant_ref())?,
            _ => return Ok(()),
        };
        grant.validate_new_principal_limits(self.config.capital.cap)
    }

    pub fn preflight_capital_command(&self, command: &CapitalCommand, now_ms: u64) -> Result<()> {
        if CapitalCommand::from_json(&command.to_json())? != *command || now_ms > i64::MAX as u64 {
            return Err(EconError::InvalidInput(
                "noncanonical capital command or authority timestamp".into(),
            ));
        }
        if self.capital_command_receipt(command)?.is_some() {
            return Ok(());
        }
        if self.capital.pending.is_some() {
            return Err(EconError::Conflict {
                what: "capital command awaiting durable Journal acknowledgment",
            });
        }
        self.seq.checked_add(1).ok_or(EconError::Overflow("capital event sequence"))?;
        self.stage_capital(command, now_ms)
            .map(|_| ())
    }

    /// Called by the sole account owner after it authenticates the managing principal,
    /// verifies operator issuance for grant changes, and validates any Worker definition.
    /// The authority timestamp comes from the owner, never the management request.
    pub fn propose_capital_command(
        &mut self,
        command: &CapitalCommand,
        now_ms: u64,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<CapitalSubmission> {
        let command_json = command.to_json();
        if CapitalCommand::from_json(&command_json)? != *command {
            return Err(EconError::InvalidInput(
                "noncanonical capital command".into(),
            ));
        }
        if let Some(receipt) = self.capital_command_receipt(command)? {
            return Ok(receipt);
        }
        if logical.timeline_id != self.timeline || now_ms > i64::MAX as u64 {
            return Err(EconError::InvalidInput(
                "capital command clock outside the owning domain".into(),
            ));
        }
        if self.capital.pending.is_some() {
            return Err(EconError::Conflict {
                what: "capital command awaiting durable Journal acknowledgment",
            });
        }
        let sequence = self
            .seq
            .checked_add(1)
            .ok_or(EconError::Overflow("capital event sequence"))?;
        let revision = self
            .financial_revision
            .checked_add(1)
            .ok_or(EconError::Overflow("capital financial revision"))?;
        let posting = self.stage_capital(command, now_ms)?;
        let payload = self.capital_payload(command_json, now_ms, &posting.effect);
        self.seq = sequence;
        self.financial_revision = revision;
        let event = self.issue_event(
            DomainEventType::CapitalManagementInstalled,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        let receipt = self.commit_capital(command, &event, posting, true);
        self.emit(event);
        Ok(CapitalSubmission::Pending(receipt))
    }

    /// The owner calls this only after validating the Journal session and verified
    /// durable prefix, and locating this exact queued event in that prefix.
    pub fn ack_capital_command(
        &mut self,
        epoch: u64,
        sequence: u64,
        event_id: Digest,
    ) -> Result<Option<CapitalReceipt>> {
        let Some(pending) = self.capital.pending_receipt() else {
            return Ok(None);
        };
        if (pending.epoch, pending.sequence, pending.event_id) != (epoch, sequence, event_id) {
            return Err(EconError::Conflict {
                what: "capital Journal acknowledgment does not identify the pending event",
            });
        }
        let receipt = pending.clone();
        self.ledger.release_capital_credits(&self.config.quote,
            &self.capital.pending.as_ref().expect("pending receipt").credits)?;
        self.capital.pending = None;
        Ok(Some(receipt))
    }

    fn capital_payload(&self, command: Json, now_ms: u64, effect: &Json) -> Json {
        let descriptor = &self.config.descriptor;
        Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("account", Json::str(descriptor.account.as_str()))
            .set("venue", Json::str(descriptor.venue.as_str()))
            .set("product", Json::str(descriptor.product.as_str()))
            .set("settlement_asset", Json::str(self.config.quote.as_str()))
            .set("authority_time_ms", Json::int(now_ms as i64))
            .set("command", command)
            .set("effect", effect.clone())
    }

    fn commit_capital(
        &mut self,
        command: &CapitalCommand,
        event: &DomainEvent,
        mut posting: CapitalPosting,
        waiting: bool,
    ) -> CapitalReceipt {
        let position = posting.position.take();
        let receipt = CapitalReceipt {
            command_id: command.command_id.clone(),
            command_digest: Digest::of_json(&command.to_json()),
            epoch: event.stream_epoch,
            sequence: event.sequence,
            event_id: event.event_id,
            effect: posting.effect,
        };
        if waiting {
            self.capital.pending = Some(PendingCapital {
                command_id: command.command_id.clone(),
                affected_strategies: posting.affected,
                all_managed: posting.all_managed,
                credits: posting.credits,
                returned: posting.returned,
            });
        }
        if let Some(grant) = posting.grant {
            if self.capital.grant().is_some_and(|old| old.generation != grant.generation) {
                self.capital.retire_grant_contracts();
            }
            self.capital.grant = Some(grant);
        }
        if matches!(command.action, CapitalAction::Allocate { .. })
            && self.config.descriptor.mode.uses_native_venue()
            && self.capital.grant().is_some_and(|grant| grant.account_liability == CapitalAccountLiability::FullUsdMWallet)
            && self.account_observations.usdm_origin_ms.is_none()
        {
            self.account_observations.usdm_origin_ms = event.payload.uint_field("authority_time_ms").ok();
        }
        if let Some((task, task_total, committed)) = posting.charge {
            self.capital.task_committed.insert(task, task_total);
            self.capital.committed_principal = committed;
        }
        for (id, allocation) in posting.allocations {
            self.capital
                .books
                .insert(allocation.strategy.clone(), id.clone());
            self.capital.allocations.insert(id, allocation);
        }
        if let Some((id, base, proof)) = posting.market {
            self.commit_market_binding(id, base, proof);
        }
        if let Some((grant, contract)) = posting.contract {
            if let Some(id) = &contract.execution_id {
                self.capital.executions.insert(id.clone(), None);
            }
            self.capital
                .contract_books
                .insert(contract.contract_id.clone(), contract.strategy.clone());
            self.capital
                .contracts
                .insert(contract.strategy.clone(), (grant, contract));
        }
        self.capital
            .receipts
            .insert(command.command_id.clone(), receipt.clone());
        self.ledger
            .commit_capital_cash(&self.config.quote, posting.cash, self.capital.pending.as_ref().map(|p| &p.credits));
        if let Some(position) = position {
            for (strategy, lots) in position.lots {
                self.ledger
                    .replace_lots_after_transfer(&strategy, lots)
                    .expect("staged position transfer book");
            }
            let asset = position.record.asset.clone();
            let mut total = Cash::ZERO;
            for source in &position.record.sources {
                self.ledger
                    .strategy_mut(&source.source_strategy)
                    .expect("staged transfer source")
                    .assets
                    .debit_free(&asset, source.quantity)
                    .expect("staged transfer free inventory");
                total = total
                    .checked_add(source.quantity)
                    .expect("staged transfer quantity");
            }
            self.ledger
                .strategy_mut(&position.record.destination_strategy)
                .expect("staged transfer destination")
                .assets
                .credit_free(&asset, total)
                .expect("staged transfer free inventory");
            self.capital.record_transfer(position.record, position.flows);
        }
        receipt
    }

    /// The owner observes expiry. Time queries and historical replay never read a wall clock.
    pub fn observe_desk_expiry(
        &mut self, strategy: &StrategyId, now_ms: u64, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<bool> {
        if logical.timeline_id != self.timeline || now_ms > i64::MAX as u64 {
            return Err(EconError::InvalidInput("invalid desk expiry clock".into()));
        }
        let sequence = self.seq.checked_add(1).ok_or(EconError::Overflow("capital event sequence"))?;
        let Some(payload) = self.close_expired_desk(strategy, now_ms, None)? else {
            return Ok(false);
        };
        self.seq = sequence;
        let event = self.issue_event(DomainEventType::CapitalManagementInstalled, payload,
            None, None, None, None, logical, mono);
        self.emit(event);
        Ok(true)
    }

    /// Close a grant independently of strategy and order activity. Replaying a
    /// closure uses the journaled instant and generation, never the restart clock.
    pub fn observe_grant_expiry(
        &mut self, now_ms: u64, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<bool> {
        if logical.timeline_id != self.timeline || now_ms > i64::MAX as u64 {
            return Err(EconError::InvalidInput("invalid grant expiry clock".into()));
        }
        let sequence = self.seq.checked_add(1).ok_or(EconError::Overflow("grant event sequence"))?;
        let Some(payload) = self.close_expired_grant(now_ms, None)? else { return Ok(false) };
        self.seq = sequence;
        let event = self.issue_event(DomainEventType::CapitalManagementInstalled, payload,
            None, None, None, None, logical, mono);
        self.emit(event);
        Ok(true)
    }

    fn close_expired_grant(&mut self, now_ms: u64, replay: Option<&Json>) -> Result<Option<Json>> {
        if self.capital.pending.is_some() { return Ok(None); }
        let Some(g) = self.capital.confirmed_grant().filter(|g| now_ms >= g.expires_at_ms)
            else { return Ok(None) };
        let payload = Json::object()
            .set("schema", Json::str(GRANT_EXPIRY))
            .set("account", Json::str(self.config.descriptor.account.as_str()))
            .set("grant_id", Json::str(&g.grant_id))
            .set("generation", Json::int(g.generation as i64))
            .set("expires_at_ms", Json::int(g.expires_at_ms as i64))
            .set("authority_time_ms", Json::int(now_ms as i64));
        if replay.is_some_and(|row| *row != payload) {
            return Err(EconError::Conflict { what: "grant expiry does not match current authority" });
        }
        self.financial_revision = self.financial_revision.checked_add(1)
            .ok_or(EconError::Overflow("grant financial revision"))?;
        self.capital.expired_grant_generation = g.generation;
        self.capital.retire_grant_contracts();
        Ok(Some(payload))
    }

    // This fact closes one generation. It is neither a cash posting nor a user command.
    fn close_expired_desk(
        &mut self, strategy: &StrategyId, now_ms: u64, replay: Option<&Json>,
    ) -> Result<Option<Json>> {
        if self.capital.pending.is_some() {
            return Ok(None);
        }
        let Some(contract) = self.capital.confirmed_contract(strategy)
            .filter(|c| now_ms >= c.expires_at_ms)
        else { return Ok(None); };
        let payload = Json::object()
            .set("schema", Json::str(DESK_EXPIRY))
            .set("account", Json::str(self.config.descriptor.account.as_str()))
            .set("strategy_id", Json::str(strategy.as_str()))
            .set("allocation_id", Json::str(&contract.allocation_id))
            .set("contract_id", Json::str(&contract.contract_id))
            .set("generation", Json::int(contract.generation as i64))
            .set("expires_at_ms", Json::int(contract.expires_at_ms as i64))
            .set("authority_time_ms", Json::int(now_ms as i64));
        if replay.is_some_and(|row| *row != payload) {
            return Err(EconError::Conflict { what: "desk expiry does not match current contract" });
        }
        let generation = contract.generation;
        let id = contract.allocation_id.clone();
        let revision = self.financial_revision.checked_add(1)
            .ok_or(EconError::Overflow("capital financial revision"))?;
        let Some(book) = self.capital.allocations.get_mut(&id)
            .filter(|a| a.strategy == *strategy).and_then(|a| a.revolving.as_mut())
        else { return Ok(None); };
        book.closed_contract_generation = generation;
        self.financial_revision = revision;
        Ok(Some(payload))
    }

    pub(super) fn replay_capital_command(&mut self, event: &DomainEvent) -> Result<()> {
        if event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.strategy_instance.is_some()
            || event.logical_time.timeline_id != self.timeline
            || event.provenance != "economic-core"
            || self.capital.pending.is_some()
        {
            return Err(EconError::Conflict {
                what: "invalid capital Journal envelope",
            });
        }
        let schema = event.payload.str_field("schema")?;
        if schema == GRANT_EXPIRY {
            let now_ms = event.payload.uint_field("authority_time_ms")?;
            return self.close_expired_grant(now_ms, Some(&event.payload))?
                .map(|_| ()).ok_or(EconError::Conflict { what: "no matching expired grant" });
        }
        if schema == DESK_EXPIRY {
            let strategy = StrategyId::new(event.payload.str_field("strategy_id")?)?;
            let now_ms = event.payload.uint_field("authority_time_ms")?;
            return self.close_expired_desk(&strategy, now_ms, Some(&event.payload))?
                .map(|_| ()).ok_or(EconError::Conflict { what: "no matching expired desk contract" });
        }
        if schema != SCHEMA {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible capital event schema; verify exchange state and reset the profile"));
        }
        let command = CapitalCommand::from_json(field(&event.payload, "command")?)?;
        if self.capital.receipt(&command.command_id).is_some() {
            return Err(EconError::DuplicateConflict {
                key: command.command_id,
            });
        }
        let now_ms = event.payload.uint_field("authority_time_ms")?;
        let posting = self.stage_capital(&command, now_ms)?;
        let expected_payload =
            self.capital_payload(command.to_json(), now_ms, &posting.effect);
        if event.payload != expected_payload {
            return Err(EconError::Conflict {
                what: "capital event disagrees with replayed economics",
            });
        }
        self.financial_revision = self
            .financial_revision
            .checked_add(1)
            .ok_or(EconError::Overflow("capital financial revision"))?;
        self.commit_capital(&command, event, posting, false);
        Ok(())
    }

    fn stage_capital(
        &self,
        command: &CapitalCommand,
        now_ms: u64,
    ) -> Result<CapitalPosting> {
        let desk = self.desk_source_active()
            || matches!(&command.action, CapitalAction::Authorize(g) if g.desk_source.is_some());
        self.validate_new_principal_limits(command, now_ms)?;
        if desk {
            self.check_desk_command(command)?;
        }
        if !matches!(
            self.config.descriptor.mode,
            Mode::Paper | Mode::LiveControlled | Mode::Live
        ) {
            return Err(EconError::Unsupported(
                "capital management requires a native economic owner",
            ));
        }
        if !matches!(command.action, CapitalAction::Revoke(_))
            && (self.capital_domain_uncertain() || self.has_unresolved_settlement())
        {
            return Err(EconError::Conflict {
                what: "capital management requires reconciled account economics",
            });
        }
        let capital = &self.capital;
        let mut posting = CapitalPosting {
            market: None,
            grant: None,
            charge: None,
            allocations: BTreeMap::new(),
            contract: None,
            cash: CapitalCashPosting::default(),
            credits: BTreeMap::new(),
            returned: None,
            effect: Json::object(),
            affected: BTreeSet::new(),
            all_managed: false,
            position: None,
        };
        let current_grant = match &command.action {
            CapitalAction::Authorize(_) => None,
            _ => Some(self.capital_grant(command.grant_ref())?),
        };
        if !command.is_operator_command()
            && (capital.grant_expired() || current_grant.is_none_or(|grant| !grant.contains_time(now_ms) || self.stopped))
        {
            return Err(EconError::Conflict {
                what: "capital grant expired, revoked or stopped",
            });
        }
        let quote = &self.config.quote;
        let mut remaining = capital.remaining_principal();
        let cost_cut = self.account_observations.unattributed_cost_count();
        match &command.action {
            CapitalAction::Authorize(grant) => {
                if !grant.contains_time(now_ms)
                    || grant.principal_limit < capital.committed_principal
                {
                    return Err(EconError::Conflict {
                        what: "capital grant expired or below historically committed principal",
                    });
                }
                if grant.instruments.is_empty()
                    || grant.instruments.iter().any(|instrument| self.instrument_base(instrument).is_none())
                {
                    return Err(EconError::Conflict {
                        what: "capital grant requires explicit installed instrument scope",
                    });
                }
                if grant.account_liability == CapitalAccountLiability::FullUsdMWallet {
                    if !self.is_perp() || grant.principal_limit > self.config.capital.cap
                        || grant.instruments.iter().any(|instrument| self.instrument_base(instrument).is_none())
                        || !self.perp_owners.is_empty() && !self.perp_owners.keys().all(|i| grant.instruments.contains(i) || self.personal_markets.contains_key(i)) {
                        return Err(EconError::Conflict { what: "full USD-M wallet authority is outside the native account and risk scope" });
                    }
                    if capital.grant().is_none() && grant.principal_limit > self.ledger.available_unallocated(quote)? {
                        return Err(EconError::Conflict { what: "configured USD-M trading principal exceeds observed wallet cash" });
                    }
                }
                let expected = match capital.grant() {
                    Some(previous) => {
                        if previous.grant_id != grant.grant_id
                            || previous.credential_binding != grant.credential_binding
                            || previous.desk_source != grant.desk_source && !(desk && capital.grant_expired() && previous.desk_source.is_some())
                            || desk && previous.principal != grant.principal
                        {
                            return Err(EconError::Conflict {
                                what: "capital pool identity or credential binding changed",
                            });
                        }
                        if previous.account_liability != grant.account_liability
                            || (grant.account_liability == CapitalAccountLiability::FullUsdMWallet
                                && previous.principal_limit != grant.principal_limit) {
                            return Err(EconError::Conflict { what: "USD-M wallet liability or reviewed principal changed on renewal" });
                        }
                        previous
                            .generation
                            .checked_add(1)
                            .ok_or(EconError::Overflow("capital grant generation"))?
                    }
                    None => 1,
                };
                if grant.generation != expected {
                    return Err(EconError::StaleGeneration {
                        expected,
                        observed: grant.generation,
                    });
                }
                if capital.task_committed.iter().any(|(task, committed)|
                    committed.is_positive() && grant.task_limits.get(task)
                        .is_none_or(|limit| limit.max_principal < *committed))
                {
                    return Err(EconError::Conflict {
                        what: "capital grant omits or falls below historically committed task capital",
                    });
                }
                remaining = grant
                    .principal_limit
                    .checked_sub(capital.committed_principal)?;
                posting.grant = Some(grant.clone());
                posting.all_managed = true;
            }
            CapitalAction::Revoke(_) => {
                let mut grant = current_grant.expect("validated grant").clone();
                grant.revoked = true;
                posting.grant = Some(grant);
                posting.all_managed = true;
            }
            CapitalAction::Allocate {
                task_id,
                allocation,
                ..
            } => {
                if allocation.pending_symbol.is_some() && task_id != "desktop" {
                    return Err(EconError::Unsupported("private symbol requires desktop allocation"));
                }
                self.check_new_capital_book(&posting, allocation)?;
                let task = self.capital_task(task_id)?;
                posting.charge =
                    Some(self.stage_principal_charge(task_id, task, allocation.amount)?);
                self.stage_new_principal_cash(
                    &mut posting,
                    &allocation.strategy,
                    allocation.amount,
                )?;
                remaining = remaining.checked_sub(allocation.amount)?;
                posting.install_allocation(
                    task_id,
                    allocation,
                    task.allow_additional_principal,
                    None,
                    cost_cut,
                );
            }
            CapitalAction::AddPrincipal {
                allocation_id,
                amount,
                ..
            } => {
                let mut allocation = self.capital_allocation(allocation_id)?.clone();
                let task = self.capital_task(&allocation.task_id)?;
                if !allocation.allow_additional_principal {
                    return Err(EconError::Conflict {
                        what: "capital allocation disallows additional principal",
                    });
                }
                posting.charge =
                    Some(self.stage_principal_charge(&allocation.task_id, task, *amount)?);
                self.stage_new_principal_cash(&mut posting, &allocation.strategy, *amount)?;
                remaining = remaining.checked_sub(*amount)?;
                allocation.principal = allocation.principal.checked_add(*amount)?;
                let sources = &mut allocation.principal_sources;
                sources.added = sources.added.checked_add(*amount)?;
                posting.update_allocation(allocation);
            }
            CapitalAction::ReturnPrincipal { allocation_id, amount, other_cash, .. } => {
                self.stage_desk_return(&mut posting, allocation_id, *amount, *other_cash, now_ms)?;
                remaining = remaining.checked_add(*amount)?;
            }
            CapitalAction::ExitPrincipal {
                allocation_id, amount, other_cash, financial_revision, expires_at_ms, ..
            } => {
                // This one-shot approval is independent of the revoked or expired
                // grant. Its financial revision is consumed by this very posting.
                if !desk
                    || !matches!(self.config.descriptor.mode, Mode::LiveControlled | Mode::Live)
                    || !capital.grant_expired() && current_grant.expect("validated grant").contains_time(now_ms)
                    || *financial_revision != self.financial_revision
                    || now_ms >= *expires_at_ms
                    || expires_at_ms.saturating_sub(now_ms) > CapitalCommand::MAX_EXIT_REVIEW_MS
                {
                    return Err(EconError::Conflict {
                        what: "desk exit requires an inactive grant and current operator review",
                    });
                }
                // Revocation masks active_contract even before the original
                // contract deadline. Never use that as proof of a clean exit.
                let book = self.capital_allocation(allocation_id)?;
                if !capital.grant_expired() && capital.contract(&book.strategy).is_some_and(|c| now_ms < c.expires_at_ms
                    && book.revolving.as_ref().is_none_or(|r| r.closed_contract_generation < c.generation))
                    || self.active_orders().next().is_some()
                {
                    return Err(EconError::Conflict {
                        what: "desk exit requires closed orders and an inactive contract",
                    });
                }
                self.stage_desk_return(&mut posting, allocation_id, *amount, *other_cash, now_ms)?;
                remaining = remaining.checked_add(*amount)?;
            }
            CapitalAction::Split {
                source_allocation_id,
                allocations,
                ..
            } => {
                if allocations.len() != 2 && !(desk && allocations.len() == 1) {
                    return Err(EconError::InvalidInput(
                        "invalid transfer destination count".into(),
                    ));
                }
                let mut source = self.capital_allocation(source_allocation_id)?.clone();
                let task = self.capital_task(&source.task_id)?;
                self.require_capital_book_clear(&source.strategy, desk)?;
                let total = allocations.iter().try_fold(Cash::ZERO, |sum, allocation| {
                    sum.checked_add(allocation.amount)
                })?;
                let (free, deployed) = self.capital_book_amounts(&source.strategy)?;
                // Only fully reconciled cash moves between desk books. Split
                // proceeds preserve their original funding classification.
                let (principal, mut other) = if desk {
                    self.verified_desk_principal(&source, free)?;
                    source.return_parts(total)?
                } else {
                    let movable = source.principal.checked_sub(deployed)?.max(Cash::ZERO).min(free);
                    if total > movable {
                        return Err(EconError::LimitExceeded {
                            rule: "transferable_source_principal",
                            limit: movable.to_canonical(), observed: total.to_canonical(),
                        });
                    }
                    (total, Cash::ZERO)
                };
                if let Some(r) = source.revolving.as_mut() {
                    r.other_out = r.other_out.checked_add(other)?;
                }
                for allocation in allocations {
                    if allocation.pending_symbol.is_some() || !allocation.amount.is_positive()
                        || allocation.strategy == source.strategy
                        || posting.affected.contains(&allocation.strategy)
                        || posting.allocations.contains_key(&allocation.allocation_id)
                    {
                        return Err(EconError::Unsupported("invalid or duplicate transfer destination"));
                    }
                    // Priority follows the signed request order, never map iteration.
                    let gains = other.min(allocation.amount);
                    other = other.checked_sub(gains)?;
                    let basis = allocation.amount.checked_sub(gains)?;
                    let prior = capital.allocation(&allocation.allocation_id);
                    if let Some(target) = prior {
                        if !desk || target.task_id != source.task_id || target.strategy != allocation.strategy
                            || !target.allow_additional_principal || !task.allow_additional_principal
                            || target.allow_additional_principal != allocation.allow_additional_principal
                            || !capital.grant().and_then(|g| g.desk_source.as_ref())
                                .is_some_and(|s| s.rotation_tasks.contains(&source.task_id))
                            || capital.active_contract(&target.strategy, now_ms).is_some()
                        {
                            return Err(EconError::Conflict { what: "transfer outside approved idle book" });
                        }
                        self.require_capital_book_clear(&target.strategy, true)?;
                        self.verified_desk_principal(target, self.capital_book_cash(&target.strategy))?;
                        posting.update_allocation(target.clone());
                    } else {
                        self.check_new_capital_book(&posting, allocation)?;
                        let mut empty = allocation.clone();
                        empty.amount = Cash::ZERO;
                        posting.install_allocation(&source.task_id, &empty,
                            task.allow_additional_principal && (desk || source.allow_additional_principal),
                            Some(source_allocation_id), cost_cut);
                    }
                    let next = posting.allocations.get_mut(&allocation.allocation_id)
                        .expect("staged destination");
                    next.principal = next.principal.checked_add(basis)?;
                    next.principal_sources.split_in = next.principal_sources.split_in.checked_add(basis)?;
                    if gains.is_positive() {
                        let r = next.revolving.get_or_insert_with(Default::default);
                        r.other_in = r.other_in.checked_add(gains)?;
                    }
                    let cash = self.capital_book_cash(&allocation.strategy).checked_add(allocation.amount)?;
                    posting.cash.strategy_cash.insert(allocation.strategy.clone(), cash);
                }
                source.principal = source.principal.checked_sub(principal)?;
                let sources = &mut source.principal_sources;
                sources.split_out = sources.split_out.checked_add(principal)?;
                posting.cash.strategy_cash.insert(source.strategy.clone(), free.checked_sub(total)?);
                posting.update_allocation(source);
            }
            CapitalAction::TransferPosition {
                task_id,
                allocation_id,
                strategy_id,
                instrument,
                asset,
                sources,
                financial_revision,
                ..
            } => {
                let grant = current_grant.expect("validated grant");
                let scope = grant.desk_source.as_ref().ok_or(EconError::Conflict {
                    what: "position transfer requires a desk-sourced grant",
                })?;
                if !self.desk_source_active() || *financial_revision != self.financial_revision {
                    return Err(EconError::Conflict {
                        what: "position transfer review revision or source authority changed",
                    });
                }
                if self.is_perp() {
                    return Err(EconError::Unsupported(
                        "position transfer excludes perpetual positions",
                    ));
                }
                if asset == quote
                    || self.instrument_base(instrument) != Some(asset)
                    || !self.desk_instrument_allowed(grant, instrument)
                {
                    return Err(EconError::Conflict {
                        what: "position transfer instrument, asset or grant scope mismatch",
                    });
                }
                self.capital_task(task_id)?;
                if strategy_id.as_str() == crate::capital::DESK || !scope.allows(task_id, strategy_id) {
                    return Err(EconError::Conflict {
                        what: "position transfer strategy outside approved task scope",
                    });
                }
                if sources.is_empty() {
                    return Err(EconError::InvalidInput(
                        "position transfer requires at least one source".into(),
                    ));
                }
                let destination = match self.capital.allocation(allocation_id) {
                    Some(existing) => {
                        if existing.strategy != *strategy_id
                            || existing.task_id != *task_id
                            || existing.revolving.is_none()
                            || existing
                                .bound_instrument
                                .as_ref()
                                .is_some_and(|bound| bound != instrument)
                            || existing.unattributed_cost_cut != cost_cut
                        {
                            return Err(EconError::Conflict {
                                what: "position transfer destination allocation is incompatible",
                            });
                        }
                        Some(existing.clone())
                    }
                    None => {
                        if self.capital.allocation_for_strategy(strategy_id).is_some() {
                            return Err(EconError::Conflict {
                                what: "position transfer destination strategy already owns another book",
                            });
                        }
                        if self.ledger.strategy(strategy_id).is_some_and(|book| {
                            !book.lots.is_empty()
                                || book
                                    .assets
                                    .assets()
                                    .any(|(_, balance)| *balance != Default::default())
                                || !book.lifetime_bought.is_zero()
                                || !book.lifetime_sold.is_zero()
                                || !book.realized_pnl.is_zero()
                        }) || self
                            .orders
                            .obligations()
                            .any(|order| &order.strategy == strategy_id)
                        {
                            return Err(EconError::Conflict {
                                what: "legacy capital or financial history already owns the destination strategy book",
                            });
                        }
                        None
                    }
                };
                if self.ledger.strategy(strategy_id).is_some_and(|book| {
                    !book.assets.balance(asset).settlement_due.is_zero()
                }) {
                    return Err(EconError::Conflict {
                        what: "position transfer destination has settlement due on this asset",
                    });
                }
                let mut updated_lots = BTreeMap::<StrategyId, Vec<Lot>>::new();
                let mut destination_lots: Vec<Lot> = self
                    .ledger
                    .strategy(strategy_id)
                    .map(|book| book.lots.clone())
                    .unwrap_or_default();
                let mut source_records = Vec::with_capacity(sources.len());
                let mut transferred = Cash::ZERO;
                let mut seen_sources = BTreeSet::new();
                for source in sources {
                    if source.source_strategy == *strategy_id
                        || !seen_sources.insert(source.source_strategy.clone())
                        || !source.quantity.is_positive()
                    {
                        return Err(EconError::InvalidInput(
                            "invalid or duplicate position transfer source".into(),
                        ));
                    }
                    if source.source_strategy.as_str() != crate::capital::DESK
                        && self
                            .capital
                            .allocation_for_strategy(&source.source_strategy)
                            .is_none_or(|book| {
                                book.task_id != *task_id || book.revolving.is_none()
                            })
                    {
                        return Err(EconError::Conflict {
                            what: "position transfer source outside approved task",
                        });
                    }
                    let book = self.ledger.strategy(&source.source_strategy).ok_or(
                        EconError::NotFound {
                            what: "position transfer source book",
                        },
                    )?;
                    let available = book.assets.balance(asset).free;
                    if available < source.quantity
                        || book.lot_qty(asset)? != book.assets.total(asset)?
                        || book.lot_qty(asset)? < source.quantity
                    {
                        return Err(EconError::InsufficientInventory {
                            asset: asset.as_str().to_owned(),
                            required: source.quantity.to_canonical(),
                            available: available.to_canonical(),
                        });
                    }
                    let mut remaining = source.quantity;
                    let mut legs = Vec::new();
                    let mut kept_lots = Vec::with_capacity(book.lots.len());
                    for lot in &book.lots {
                        if remaining.is_zero() || &lot.asset != asset {
                            kept_lots.push(lot.clone());
                            continue;
                        }
                        let fill_ref = lot.fill_ref.ok_or(EconError::Conflict {
                            what: "position transfer requires original fill evidence",
                        })?;
                        let take = lot.qty.min(remaining);
                        let moved_cost = if take == lot.qty {
                            lot.cost
                        } else {
                            crate::fixed::scale_ratio(
                                lot.cost,
                                take.raw(),
                                lot.qty.raw(),
                                false,
                            )?
                        };
                        let after_qty = lot.qty.checked_sub(take)?;
                        let open_before = lot.open_entry_fee()?;
                        let open_after = open_entry_fee_at(lot, after_qty)?;
                        let moved_fee = open_before.checked_sub(open_after)?;
                        legs.push(PositionTransferLeg {
                            fill_ref,
                            at_ns: lot.at_ns,
                            quantity: take,
                            cost: moved_cost,
                            entry_fee: moved_fee,
                        });
                        destination_lots.push(Lot {
                            asset: asset.clone(),
                            qty: take,
                            cost: moved_cost,
                            delivered: take,
                            entry_fee: moved_fee,
                            at_ns: lot.at_ns,
                            fill_ref: Some(fill_ref),
                        });
                        if take != lot.qty {
                            let mut kept = lot.clone();
                            kept.qty = after_qty;
                            kept.cost = lot.cost.checked_sub(moved_cost)?;
                            kept_lots.push(kept);
                        }
                        remaining = remaining.checked_sub(take)?;
                    }
                    if !remaining.is_zero() {
                        return Err(EconError::InsufficientInventory {
                            asset: asset.as_str().to_owned(),
                            required: source.quantity.to_canonical(),
                            available: available.to_canonical(),
                        });
                    }
                    updated_lots.insert(source.source_strategy.clone(), kept_lots);
                    source_records.push(PositionTransferSourceRecord {
                        source_strategy: source.source_strategy.clone(),
                        quantity: source.quantity,
                        legs,
                    });
                    transferred = transferred.checked_add(source.quantity)?;
                }
                destination_lots.sort_by_key(|lot| lot.at_ns);
                updated_lots.insert(strategy_id.clone(), destination_lots);
                let record = PositionTransferRecord {
                    command_id: command.command_id.clone(),
                    instrument: instrument.clone(),
                    asset: asset.clone(),
                    task_id: task_id.clone(),
                    destination_strategy: strategy_id.clone(),
                    destination_allocation_id: allocation_id.clone(),
                    sources: source_records,
                };
                match destination {
                    Some(mut existing) => {
                        existing.bound_instrument = Some(instrument.clone());
                        posting.update_allocation(existing);
                    }
                    None => {
                        posting.update_allocation(CapitalAllocation {
                            allocation_id: allocation_id.clone(),
                            task_id: task_id.clone(),
                            strategy: strategy_id.clone(),
                            principal: Cash::ZERO,
                            allow_additional_principal: false,
                            principal_sources: CapitalPrincipalSources::default(),
                            revolving: Some(RevolvingBook::default()),
                            bound_instrument: Some(instrument.clone()),
                            unattributed_cost_cut: cost_cut,
                        });
                        posting
                            .cash
                            .strategy_cash
                            .insert(strategy_id.clone(), Cash::ZERO);
                    }
                }
                // Unchanged source allocations are part of the affected set:
                // a pending transfer fences both sides of the movement.
                for source in sources {
                    if let Some(allocation) =
                        self.capital.allocation_for_strategy(&source.source_strategy)
                    {
                        if !posting.allocations.contains_key(&allocation.allocation_id) {
                            posting.update_allocation(allocation.clone());
                        }
                    }
                }
                posting.position = Some(PositionPosting {
                    flows: capital.transferred_basis(&record)?,
                    lots: updated_lots,
                    record,
                });
                posting.effect = posting
                    .effect
                    .set(
                        "position_transfer",
                        Json::object()
                            .set("instrument", Json::str(instrument.as_str()))
                            .set("asset", Json::str(asset.as_str()))
                            .set("quantity", cash_json(transferred))
                            .set("destination_strategy", Json::str(strategy_id.as_str()))
                            .set(
                                "destination_allocation_id",
                                Json::str(allocation_id),
                            )
                            .set(
                                "sources",
                                Json::array(
                                    sources
                                        .iter()
                                        .map(|source| {
                                            Json::object()
                                                .set(
                                                    "source_strategy",
                                                    Json::str(source.source_strategy.as_str()),
                                                )
                                                .set("quantity", cash_json(source.quantity))
                                        })
                                        .collect(),
                                ),
                            ),
                    );
            }
            CapitalAction::ActivateContract { grant, contract } => {
                let mut allocation = self.capital_allocation(&contract.allocation_id)?.clone();
                self.capital_task(&allocation.task_id)?;
                contract.check_execution_scope(self.config.descriptor.mode)?;
                if !capital.task_commitment_covered(&allocation.task_id) {
                    return Err(EconError::Conflict {
                        what: "capital task grant falls below historically committed principal",
                    });
                }
                let current_grant = current_grant.expect("validated grant");
                if self.is_perp() && self.config.descriptor.mode.uses_native_venue()
                    && current_grant.account_liability != CapitalAccountLiability::FullUsdMWallet {
                    return Err(EconError::Conflict { what: "CAPITAL_USDM_FULL_WALLET_APPROVAL_REQUIRED" });
                }
                // A takeover book may hold only transferred inventory and no
                // cash principal. Its contract still needs an actual basis:
                // either positive trading capacity or an explicit transfer in.
                let position_funded = desk && allocation.bound_instrument.as_ref()
                    .and_then(|id| self.instrument_base(id))
                    .zip(self.ledger.strategy(&contract.strategy))
                    .is_some_and(|(asset, book)| book.assets.balance(asset).free.is_positive());
                if allocation.strategy != contract.strategy
                    || !(capital.trading_limit(&allocation)?.is_positive() || position_funded)
                    || !desk && contract.definition.get("desk_limits_v2").is_some()
                    || contract.expires_at_ms <= now_ms
                    || contract.expires_at_ms > current_grant.expires_at_ms
                {
                    return Err(EconError::Conflict {
                        what: "capital contract outside allocation or grant expiry",
                    });
                }
                let route = contract
                    .definition
                    .config_str("instrument")?
                    .map(InstrumentId::new)
                    .transpose()?;
                let domain = &self.config.descriptor;
                let binance = contract.definition.get("personal_symbol_v1");
                if let Some(row) = binance {
                    let id = route.as_ref().ok_or(EconError::Unsupported("missing symbol"))?;
                    let base = AssetId::new(row.str_field("base")?)?;
                    let primary = StrategyId::new(row.str_field("primary_owner")?)?;
                    validate_instrument_assets(domain.venue.as_str(),domain.product,id.as_str(),base.as_str(),self.config.quote.as_str())?;
                    if desk || current_grant.principal != "private-operator"
                        || allocation.task_id != "desktop" || !domain.mode.uses_native_venue()
                        || domain.venue.as_str() != "binance" || self.perp_hedge_mode
                        || row.str_field("owner")? != contract.strategy.as_str()
                        || row.str_field("quote")? != self.config.quote.as_str()
                        || row.int_field("fee_upper_bps")? != self.config.fee_bps.0
                        || !current_grant.instruments.contains(&domain.instrument)
                        || self.is_perp() && (current_grant.account_liability != CapitalAccountLiability::FullUsdMWallet
                            || self.capital.allocations().any(|a| a.strategy != contract.strategy && a.bound_instrument.as_ref() == Some(id))
                            || self.perp_owners.get(&domain.instrument).is_some_and(|old|old!=&primary))
                        || allocation.bound_instrument.as_ref().is_some_and(|old|old!=id) {
                        return Err(EconError::Unsupported("invalid personal symbol authority"));
                    }
                    if let Some(old)=self.personal_markets.get(id) {
                        if old!=row { return Err(EconError::Unsupported("symbol owner or terms changed")); }
                    } else {
                        if self.additional_spot_bases.len()>=63 || self.instrument_base(id).is_some()
                            || domain.settlement_assets.contains(&base) || self.ledger.total(&base)?!=Cash::ZERO
                            || self.is_perp() &&
                                (primary==contract.strategy || self.perp_owners.values().any(|s|s==&contract.strategy)) {
                            return Err(EconError::Unsupported("duplicate or occupied personal symbol"));
                        }
                        posting.market=Some((id.clone(),base,row.clone()));
                        posting.effect=posting.effect.set("registered_symbol",Json::str(id.as_str()));
                    }
                }
                if binance.is_none()
                    && route.as_ref().is_none_or(|route| {
                        !current_grant.instruments.contains(route)
                            || allocation.bound_instrument.as_ref().is_some_and(|bound| bound != route)
                    })
                {
                    return Err(EconError::Conflict {
                        what: "capital contract instrument outside grant or stable book",
                    });
                }
                if posting.market.is_none() && !self.perp_owners.is_empty() && route.as_ref().and_then(|i| self.perp_owners.get(i)) != Some(&contract.strategy) {
                    return Err(EconError::Conflict { what: "perpetual instrument belongs to another strategy" });
                }
                if capital
                    .contract_books
                    .get(&contract.contract_id)
                    .is_some_and(|owner| *owner != contract.strategy)
                {
                    return Err(EconError::Conflict {
                        what: "contract identity already assigned to a different capital book",
                    });
                }
                let expected = match capital.contract(&contract.strategy) {
                    Some(previous) => previous
                        .generation
                        .checked_add(1)
                        .ok_or(EconError::Overflow("capital contract generation"))?,
                    None => 1,
                };
                if contract.generation != expected {
                    return Err(EconError::StaleGeneration {
                        expected,
                        observed: contract.generation,
                    });
                }
                self.require_capital_book_clear(&contract.strategy, false)?;
                if let Some(id) = contract.execution_id.as_ref() {
                    if capital.executions.contains_key(id) {
                        return Err(EconError::DuplicateConflict { key: id.clone() });
                    }
                }
                allocation.bound_instrument = route.or(allocation.bound_instrument);
                posting.update_allocation(allocation);
                posting.contract = Some((grant.clone(), contract.clone()));
                posting.effect = posting
                    .effect
                    .set("contract_id", Json::str(&contract.contract_id))
                    .set("contract_generation", Json::int(contract.generation as i64))
                    .set(
                        "execution_id",
                        contract
                            .execution_id
                            .as_ref()
                            .map(Json::str)
                            .unwrap_or(Json::Null),
                    );
            }
        }
        if desk {
            self.finish_desk_posting(&mut posting)?;
        }
        self.check_capital_cash_posting(&posting.cash)?;
        let rows = posting
            .affected
            .iter()
            .filter_map(|owner| {
                posting
                    .allocations
                    .values()
                    .find(|allocation| &allocation.strategy == owner)
            })
            .map(CapitalAllocation::to_json)
            .collect();
        posting.effect = posting
            .effect
            .set("remaining_principal", cash_json(remaining))
            .set("affected_allocations", Json::array(rows));
        Ok(posting)
    }

    fn stage_principal_charge(
        &self,
        id: &str,
        task: &crate::capital::CapitalTaskLimit,
        amount: Cash,
    ) -> Result<(String, Cash, Cash)> {
        if !amount.is_positive() || amount > self.capital.remaining_principal() {
            return Err(EconError::Conflict {
                what: "capital amount exceeds remaining authorized principal",
            });
        }
        let committed = self
            .capital
            .task_committed
            .get(id)
            .copied()
            .unwrap_or_default();
        let previously_funded = committed.is_positive()
            || self.desk_source_active() && self.capital.task_committed.contains_key(id);
        if previously_funded && !task.allow_additional_principal {
            return Err(EconError::Conflict {
                what: "capital task disallows additional principal",
            });
        }
        let next = committed.checked_add(amount)?;
        if next > task.max_principal {
            return Err(EconError::LimitExceeded {
                rule: "task_principal",
                limit: task.max_principal.to_canonical(),
                observed: next.to_canonical(),
            });
        }
        Ok((
            id.to_owned(),
            next,
            self.capital.committed_principal.checked_add(amount)?,
        ))
    }

    fn stage_new_principal_cash(
        &self,
        posting: &mut CapitalPosting,
        strategy: &StrategyId,
        amount: Cash,
    ) -> Result<()> {
        let quote = &self.config.quote;
        let desk = self.desk_source_active().then(|| StrategyId::new(crate::capital::DESK)).transpose()?;
        let available = match &desk {
            Some(owner) => self.capital_book_cash(owner),
            None => self.ledger.available_unallocated(quote)?,
        };
        if available < amount {
            return Err(EconError::InsufficientFunds {
                asset: quote.as_str().to_owned(),
                required: amount.to_canonical(),
                available: available.to_canonical(),
            });
        }
        if let Some(owner) = desk {
            posting.cash.desk_cash = Some((owner, available.checked_sub(amount)?));
        } else {
            posting.cash.unallocated = Some(self.ledger.unallocated(quote).checked_sub(amount)?);
        }
        posting.cash.strategy_cash.insert(
            strategy.clone(),
            self.capital_book_cash(strategy).checked_add(amount)?,
        );
        Ok(())
    }

    fn capital_book_cash(&self, owner: &StrategyId) -> Cash {
        self.ledger.strategy(owner).map_or(Cash::ZERO, |book| {
            book.assets.balance(&self.config.quote).free
        })
    }

    fn check_capital_cash_posting(&self, posting: &CapitalCashPosting) -> Result<()> {
        let quote = &self.config.quote;
        let unallocated = posting.unallocated.map_or(Ok(Cash::ZERO), |next| {
            next.checked_sub(self.ledger.unallocated(quote))
        })?;
        let desk = match &posting.desk_cash {
            Some((owner, next)) if !next.is_negative() && owner.as_str() == crate::capital::DESK
                && !posting.strategy_cash.contains_key(owner) && posting.unallocated.is_none()
                && self.desk_source_active() => next.checked_sub(self.capital_book_cash(owner))?,
            None => Cash::ZERO,
            _ => return Err(EconError::Conflict { what: "invalid desk posting" }),
        };
        let change = posting.strategy_cash.iter().try_fold(
            unallocated.checked_add(desk)?,
            |total, (owner, next)| {
                if next.is_negative() {
                    return Err(EconError::Conflict {
                        what: "negative capital posting",
                    });
                }
                total.checked_add(next.checked_sub(self.capital_book_cash(owner))?)
            },
        )?;
        if change != Cash::ZERO {
            return Err(EconError::Conflict {
                what: "capital posting violates cash conservation",
            });
        }
        Ok(())
    }

    fn capital_book_amounts(&self, owner: &StrategyId) -> Result<(Cash, Cash)> {
        let book = self.ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "capital strategy book",
        })?;
        let quote = book.assets.balance(&self.config.quote);
        let deployed = if self.is_perp() {
            self.perp
                .open_positions()
                .filter(|(strategy, _)| *strategy == owner)
                .try_fold(quote.reserved, |sum, (_, position)| {
                    sum.checked_add(position.margin)
                })?
        } else {
            book.managed_lot_basis()?
                .values()
                .try_fold(quote.reserved, |sum, (_, cost)| sum.checked_add(*cost))?
        };
        Ok((quote.free, deployed))
    }

    fn verified_capital_flat_net(
        &self,
        allocation: &CapitalAllocation,
        free: Cash,
    ) -> Result<Cash> {
        let owner = &allocation.strategy;
        let book = self.ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "capital strategy book",
        })?;
        if allocation.unattributed_cost_cut
            != self.account_observations.unattributed_cost_count()
        {
            return Err(EconError::Conflict {
                what: "an observed account fee lacks verified capital book attribution",
            });
        }
        if book.non_quote_fees.iter().any(|(asset, fee)| {
            !fee.is_zero()
                && (self.config.descriptor.product != Product::Spot
                    || self.config.descriptor.spot_fees != SpotFeePolicy::Base
                    || allocation
                        .bound_instrument
                        .as_ref()
                        .and_then(|route| self.instrument_base(route))
                        != Some(asset))
        }) {
            return Err(EconError::Conflict {
                what: "realized profit includes an unvalued non-quote fee",
            });
        }
        let trade_net = if self.is_perp() {
            let mut realized = Cash::ZERO;
            if let Some((_, positions)) = self
                .perp
                .strategies()
                .find(|(strategy, _)| *strategy == owner)
            {
                realized = positions.values().try_fold(Cash::ZERO, |sum, position| {
                    sum.checked_add(position.realized_pnl)
                })?;
            }
            realized.checked_sub(book.fees_paid)?
        } else {
            let buy_fees = self
                .orders
                .indexed_buy_fees(owner)
                .ok_or(EconError::Conflict {
                    what: "realized buy fee basis unavailable",
                })?;
            let flows = self.capital.position_transfer_flows(owner)?;
            book.realized_pnl
                .checked_sub(buy_fees)?
                .checked_add(flows.cost_in)?
                .checked_sub(flows.cost_out)?
        };
        let funding = self
            .account_observations
            .settled_funding(owner, false)?
            .ok_or(EconError::Conflict {
                what: "realized funding lacks verified book ownership",
            })?;
        let cash_witness = trade_net.checked_add(funding)?;
        let witnessed = if self.is_perp() {
            cash_witness
        } else {
            let flows = self.capital.position_transfer_flows(owner)?;
            cash_witness
                .checked_sub(flows.cost_in)?
                .checked_add(flows.cost_out)?
                .checked_sub(flows.fee_in)?
                .checked_add(flows.fee_out)?
        };
        // A separate cash proof catches unattested book movements. Account transfers
        // hit unallocated cash, while journaled principal transfers update principal
        // and free cash together. Returns of surplus reduce net inflow.
        if allocation.revolving.as_ref().is_some_and(|r| r.net != witnessed)
            || free.checked_sub(allocation.net_inflow()?)? != cash_witness
        {
            return Err(EconError::Conflict {
                what: "realized profit does not reconcile to the posted cash and fee history",
            });
        }
        Ok(witnessed)
    }

    /// A zero balance alone is not evidence of a completed withdrawal.
    /// Require an auditable principal path and no residual economic liability.
    pub fn verified_split_cash_only(&self, owner: &StrategyId) -> Result<bool> {
        let Some(a) = self.capital.allocation_for_strategy(owner) else { return Ok(false) };
        if !a.principal_sources.split_out.is_positive() {
            return Ok(false);
        }
        self.require_capital_book_clear(owner, true)?;
        self.verified_principal_cash(a)
    }

    fn verified_principal_cash(&self, a: &CapitalAllocation) -> Result<bool> {
        let s = &a.principal_sources;
        if s.initial.checked_add(s.added)?.checked_add(s.split_in)?.checked_sub(s.split_out)? != a.principal {
            return Ok(false);
        }
        let (free, deployed) = self.capital_book_amounts(&a.strategy)?;
        Ok(deployed.is_zero() && free == a.principal && self.verified_capital_flat_net(a, free)?.is_zero())
    }

    pub fn capital_book_view(
        &self,
        strategy: &StrategyId,
        marks: &BTreeMap<InstrumentId, Price>,
    ) -> Result<Json> {
        self.capital_book_projection(strategy, marks, marks)
    }

    /// Display only. An exit sells long inventory at the bid and buys back
    /// short exposure at the ask. Never feed these estimates to risk or settlement.
    pub fn capital_book_exit_view(
        &self,
        strategy: &StrategyId,
        bids: &BTreeMap<InstrumentId, Price>,
        asks: &BTreeMap<InstrumentId, Price>,
    ) -> Result<Json> {
        Ok(self.capital_book_projection(strategy, bids, asks)?
            .set("unrealized_basis", Json::str("EXIT_BEST_BID_LONG_BEST_ASK_SHORT"))
            .set("exit_fees_included", Json::Bool(false)))
    }

    fn capital_book_projection(
        &self,
        strategy: &StrategyId,
        marks: &BTreeMap<InstrumentId, Price>,
        short_marks: &BTreeMap<InstrumentId, Price>,
    ) -> Result<Json> {
        let allocation =
            self.capital
                .allocation_for_strategy(strategy)
                .ok_or(EconError::NotFound {
                    what: "capital allocation",
                })?;
        let (free, deployed) = self.capital_book_amounts(strategy)?;
        let trading_limit = self.capital.trading_limit(allocation)?;
        let flat_net = if self.capital_domain_uncertain() {
            Err(EconError::Conflict {
                what: "reconciled account evidence required",
            })
        } else {
            self.require_capital_book_clear(strategy, true)
                .and_then(|()| self.verified_capital_flat_net(allocation, free))
        };
        let unrealized = self.capital_unrealized(allocation, marks, short_marks);
        let mut row = allocation
            .to_json()
            .set("free_cash", cash_json(free))
            .set("deployed_capital", cash_json(deployed))
            .set("trading_limit", cash_json(trading_limit))
            .set(
                "cash_within_book_limit",
                cash_json(free.min(trading_limit.checked_sub(deployed)?.max(Cash::ZERO))),
            );
        if let Some(revolving) = &allocation.revolving {
            let managed = allocation.managed_principal()?;
            let realized = if !self.capital_domain_uncertain()
                && !self.settlement_blocked(strategy)
                && allocation.unattributed_cost_cut == self.account_observations.unattributed_cost_count()
                && self.ledger.strategy(strategy).is_some_and(|book|
                    book.non_quote_fees.values().all(|fee| fee.is_zero()))
            {
                cash_json(revolving.net)
            } else {
                Json::Null
            };
            row = row.set("book_realized_profit", realized)
                .set("managed_principal", cash_json(managed))
                .set("net_inflow", cash_json(allocation.net_inflow()?))
                .set("surplus", cash_json(allocation.surplus()?));
            if self.capital.pending.as_ref().is_some_and(|p| p.all_managed || p.affected_strategies.contains(strategy)) {
                row = row.set("cash_within_book_limit", cash_json(Cash::ZERO));
            }
        }
        for (key, reason, result) in [
            (
                "net_realized_profit",
                "net_realized_unavailable_reason",
                flat_net,
            ),
            (
                "unrealized_profit",
                "unrealized_unavailable_reason",
                unrealized,
            ),
        ] {
            row = match result {
                Ok(value) => row.set(key, cash_json(value)),
                Err(error) => row
                    .set(key, Json::Null)
                    .set(reason, Json::str(error.to_string())),
            };
        }
        Ok(row.set(
            "financial_revision",
            Json::int(self.financial_revision as i64),
        ))
    }

    fn capital_unrealized(
        &self,
        allocation: &CapitalAllocation,
        marks: &BTreeMap<InstrumentId, Price>,
        short_marks: &BTreeMap<InstrumentId, Price>,
    ) -> Result<Cash> {
        let owner = &allocation.strategy;
        let no_mark = EconError::NotFound {
            what: "fresh authoritative mark for open capital position",
        };
        if self.is_perp() {
            return self
                .perp
                .open_positions()
                .filter(|(strategy, _)| *strategy == owner)
                .try_fold(Cash::ZERO, |sum, (_, position)| {
                    let side_marks = if position.is_short() { short_marks } else { marks };
                    let price = side_marks
                        .get(&position.instrument)
                        .copied()
                        .filter(|price| price.is_positive())
                        .ok_or_else(|| no_mark.clone())?;
                    sum.checked_add(position.unrealized_pnl(price)?)
                });
        }
        let book = self.ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "capital strategy book",
        })?;
        book.managed_lot_basis()?
            .iter()
            .try_fold(Cash::ZERO, |sum, (asset, (qty, cost))| {
                let instrument = allocation
                    .bound_instrument
                    .as_ref()
                    .filter(|instrument| self.instrument_base(instrument) == Some(asset))
                    .ok_or(EconError::NotFound {
                        what: "verified instrument mark for historical capital inventory",
                    })?;
                let price = marks
                    .get(instrument)
                    .copied()
                    .filter(|price| price.is_positive())
                    .ok_or_else(|| no_mark.clone())?;
                sum.checked_add(
                    price
                        .mul_qty_floor(cash_to_qty(*qty)?)?
                        .checked_sub(*cost)?,
                )
            })
    }

    fn capital_grant(&self, reference: &CapitalGrantRef) -> Result<&crate::capital::CapitalGrant> {
        self.capital
            .grant()
            .filter(|grant| &grant.grant == reference)
            .ok_or(EconError::Conflict {
                what: "capital grant identity or generation mismatch",
            })
    }

    fn capital_task(&self, id: &str) -> Result<&crate::capital::CapitalTaskLimit> {
        self.capital
            .grant()
            .and_then(|grant| grant.task_limits.get(id))
            .ok_or(EconError::Conflict {
                what: "task is outside capital grant",
            })
    }

    fn capital_allocation(&self, id: &str) -> Result<&CapitalAllocation> {
        self.capital.allocation(id).ok_or(EconError::NotFound {
            what: "capital allocation",
        })
    }

    fn check_new_capital_book(
        &self,
        posting: &CapitalPosting,
        spec: &CapitalAllocationSpec,
    ) -> Result<()> {
        if spec.strategy.as_str() == crate::capital::DESK || !spec.amount.is_positive()
            || self.capital.allocation(&spec.allocation_id).is_some()
            || self
                .capital
                .allocation_for_strategy(&spec.strategy)
                .is_some()
            || posting.allocations.contains_key(&spec.allocation_id)
            || posting.affected.contains(&spec.strategy)
        {
            return Err(EconError::Conflict {
                what: "capital allocation amount, id or strategy book already used",
            });
        }
        if let Some(id) = &spec.pending_symbol {
            let domain = &self.config.descriptor;
            if !self.is_perp() || self.perp_hedge_mode || domain.venue.as_str() != "binance"
                || !domain.mode.uses_native_venue() || spec.allow_additional_principal
                || !self.capital.grant().is_some_and(|g| g.principal == "private-operator"
                    && g.account_liability == CapitalAccountLiability::FullUsdMWallet)
                || self.instrument_base(id).is_some()
                || self.capital.allocations().any(|a| a.bound_instrument.as_ref() == Some(id))
                || self.perp_owners.values().any(|s| s == &spec.strategy) {
                return Err(EconError::Unsupported("invalid pending perpetual symbol"));
            }
            let base = id.as_str().strip_suffix(self.config.quote.as_str())
                .ok_or(EconError::Unsupported("pending symbol quote mismatch"))?;
            validate_instrument_assets(domain.venue.as_str(), domain.product, id.as_str(), base, self.config.quote.as_str())?;
        } else if self.is_perp() && (if self.perp_owners.is_empty() {
            self.ledger.strategies().any(|(owner, _)| owner != &spec.strategy)
        } else {
            !self.perp_owners.values().any(|s| s == &spec.strategy)
                || self.ledger.strategies().any(|(s,_)| !self.perp_owners.values().any(|owner| s == owner))
        })
        {
            return Err(EconError::Conflict {
                what: "perpetual margin and funding require one attributable strategy book",
            });
        }
        let existing_assets = self.ledger.strategy(&spec.strategy).is_some_and(|book| {
            !book.lots.is_empty()
                || book
                    .assets
                    .assets()
                    .any(|(_, balance)| *balance != Default::default())
                || !book.lifetime_bought.is_zero()
                || !book.lifetime_sold.is_zero()
                || !book.realized_pnl.is_zero()
        });
        if existing_assets
            || self
                .orders
                .obligations()
                .any(|order| order.strategy == spec.strategy)
        {
            return Err(EconError::Conflict {
                what: "legacy capital or financial history already owns the target strategy book",
            });
        }
        Ok(())
    }

    pub(super) fn require_capital_book_clear(&self, owner: &StrategyId, flat: bool) -> Result<()> {
        let book = self.ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "capital strategy book",
        })?;
        let uncertain = EconError::Conflict {
            what:
                "capital book has open or unknown orders, positions, or settlement responsibility",
        };
        if self.settlement_blocked(owner)
            || (flat
                && (!book.lots.is_empty()
                    || self
                        .perp
                        .open_positions()
                        .any(|(strategy, _)| strategy == owner)))
        {
            return Err(uncertain);
        }

        // A contract handoff can carry existing reservations only when each is tied
        // to a confirmed native order and a specific historical contract generation.
        // An unconfirmed send/cancel, or another use of reserved cash, blocks handoff.
        let mut confirmed_reserves = BTreeMap::<AssetId, Cash>::new();
        for order in self
            .orders
            .obligations()
            .filter(|order| &order.strategy == owner && self.order_obligation_open(order))
        {
            if flat || !self.confirmed_capital_order(order) {
                return Err(uncertain);
            }
            let mut add = |asset: &AssetId, amount: Cash| -> Result<()> {
                if amount.is_positive() {
                    let reserved = confirmed_reserves.entry(asset.clone()).or_default();
                    *reserved = reserved.checked_add(amount)?;
                }
                Ok(())
            };
            add(&self.config.quote, order.reserved_cash)?;
            let base = self
                .instrument_base(&order.instrument)
                .ok_or(EconError::NotFound {
                    what: "resting order asset binding",
                })?;
            add(base, order.reserved_qty)?;
            if let SpotFeePolicy::Third { asset, .. } = &self.config.descriptor.spot_fees {
                add(asset, order.reserved_fee)?;
            } else if !order.reserved_fee.is_zero() {
                return Err(uncertain);
            }
        }
        let assets_unsettled = book.assets.assets().any(|(asset, balance)| {
            balance.reserved != confirmed_reserves.remove(asset).unwrap_or_default()
                || !balance.settlement_due.is_zero()
                || (flat && asset != &self.config.quote && !balance.free.is_zero())
        });
        if assets_unsettled || !confirmed_reserves.is_empty() {
            return Err(uncertain);
        }
        Ok(())
    }

    fn confirmed_capital_order(&self, order: &OrderEntry) -> bool {
        if !matches!(order.state, OrderState::Acked | OrderState::PartiallyFilled)
            || (order.cancel_attempt.is_some()
                && order.cancel_transport != Some(crate::event::TransportKind::CancelProvenNotSent))
        {
            return false;
        }
        let Some(native) = order.venue_order_id.as_deref().filter(|id| !id.is_empty()) else {
            return false;
        };
        let Some(ownership) = self.capital.order_owner(&order.id) else {
            return false;
        };
        let Some(allocation) = self.capital.allocation_for_strategy(&order.strategy) else {
            return false;
        };
        let Some(current) = self.capital.contract(&order.strategy) else {
            return false;
        };
        self.venue_index
            .get(&self.venue_order_key(&order.instrument, native))
            == Some(&order.id)
            && ownership.strategy == order.strategy
            && ownership.allocation_id == allocation.allocation_id
            && ownership.generation <= current.generation
    }

    pub(super) fn managed_placement_open(&self, owner: &StrategyId) -> bool {
        if self.desk_source_active() && (!self.desk_risk_clear()
            || self.account_observations.unattributed_cost_count() != 0) {
            return false;
        }
        if self.capital.allocation_for_strategy(owner).is_none() {
            return true;
        }
        self.capital
            .confirmed_contract(owner)
            .is_some_and(|contract| {
                !self.capital_domain_uncertain()
                    && contract
                        .execution_id
                        .as_ref()
                        .is_none_or(|id| self.capital.execution_consumed_by(id).is_none())
            })
    }

    pub(super) fn record_capital_order_owners(
        &mut self,
        owner: CapitalOrderOwnership,
        decision: &str,
        orders: impl Iterator<Item = LogicalOrderId>,
    ) {
        if let Some(id) = &owner.execution_id {
            let consumed = self
                .capital
                .executions
                .get_mut(id)
                .expect("installed single execution");
            debug_assert!(consumed.is_none());
            *consumed = Some(decision.to_owned());
        }
        self.capital
            .order_owners
            .extend(orders.map(|id| (id, owner.clone())));
    }

    pub(super) fn replay_capital_order_owner(
        &mut self,
        event: &DomainEvent,
        receipt: &DecisionReceipt,
    ) -> Result<()> {
        let expected = if receipt.order_refs.is_empty() {
            None
        } else {
            event
                .strategy_instance
                .as_ref()
                .and_then(|owner| self.capital.order_ownership(owner))
        };
        let actual = event
            .payload
            .get("capital_order_owner")
            .map(CapitalOrderOwnership::from_json)
            .transpose()?;
        if actual != expected
            || (!receipt.order_refs.is_empty()
                && event.strategy_instance.as_ref().is_some_and(|owner| {
                    self.capital.allocation_for_strategy(owner).is_some()
                        && !self.managed_placement_open(owner)
                }))
        {
            return Err(EconError::Conflict {
                what: "replayed order does not match managed contract ownership",
            });
        }
        if let Some(owner) = actual {
            if self.capital.allocation_for_strategy(&owner.strategy)
                .and_then(|a| a.bound_instrument.as_ref())
                .is_none_or(|bound| receipt.order_refs.iter().any(|order| &order.instrument != bound))
            {
                return Err(EconError::Conflict {
                    what: "replayed order outside its stable capital book instrument",
                });
            }
            if owner.execution_id.is_some() && receipt.order_refs.len() != 1 {
                return Err(EconError::Conflict {
                    what: "managed single execution has multiple orders",
                });
            }
            self.record_capital_order_owners(
                owner,
                &receipt.decision_key,
                receipt
                    .order_refs
                    .iter()
                    .map(|order| order.logical_order_id),
            );
        }
        Ok(())
    }

    pub(super) fn check_capital_state(&self) -> Result<()> {
        let state = &self.capital;
        if state.grant().is_none() {
            if state != &CapitalState::default()
            {
                return Err(EconError::Conflict {
                    what: "economic capital state has no grant",
                });
            }
            return Ok(());
        }
        self.check_desk_state()?;
        let mut principal_by_task = BTreeMap::<String, Cash>::new();
        for allocation in state.allocations() {
            if allocation.strategy.as_str() == crate::capital::DESK {
                return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: manual book cannot be a strategy allocation"));
            }
            if self.ledger.strategy(&allocation.strategy).is_none()
                || allocation.principal.is_negative()
                || state.trading_limit(allocation).is_err()
            {
                return Err(EconError::Conflict {
                    what: "invalid capital book or profit allocation",
                });
            }
            let sources = &allocation.principal_sources;
            let totals = [
                sources.initial,
                sources.added,
                sources.split_in,
                sources.split_out,
            ];
            if totals.into_iter().any(Cash::is_negative)
                || sources
                    .initial
                    .checked_add(sources.added)?
                    .checked_add(sources.split_in)?
                    .checked_sub(sources.split_out)?
                    .checked_sub(allocation.revolving.as_ref().map_or(Cash::ZERO, |r| r.returned))?
                    != allocation.principal
                || sources.source_allocation_id.as_ref().is_some_and(|id| {
                    id == &allocation.allocation_id
                        || state
                            .allocation(id)
                            .is_none_or(|source| source.task_id != allocation.task_id)
                })
            {
                return Err(EconError::Conflict {
                    what: "capital principal sources do not reconcile",
                });
            }
            let task = principal_by_task
                .entry(allocation.task_id.clone())
                .or_default();
            *task = task.checked_add(allocation.principal)?;
        }
        let committed = principal_by_task
            .values()
            .try_fold(Cash::ZERO, |sum, value| sum.checked_add(*value))?;
        if principal_by_task != state.task_committed
            || committed != state.committed_principal
            || committed > state.grant().expect("grant checked").principal_limit
        {
            return Err(EconError::Conflict {
                what: "capital principal totals disagree",
            });
        }
        for (grant, contract) in state.contracts.values() {
            contract.check_execution_scope(self.config.descriptor.mode)?;
            if state
                .allocation(&contract.allocation_id)
                .is_none_or(|allocation| allocation.strategy != contract.strategy)
                || !self.desk_source_active() && contract.definition.get("desk_limits_v2").is_some()
                || state.contract_books.get(&contract.contract_id) != Some(&contract.strategy)
                || state.grant().is_none_or(|current| {
                    current.grant_id != grant.grant_id || current.generation < grant.generation
                })
                || contract
                    .execution_id
                    .as_ref()
                    .is_some_and(|id| !state.executions.contains_key(id))
            {
                return Err(EconError::Conflict {
                    what: "capital contract missing its historical allocation, grant, or execution",
                });
            }
        }
        if state
            .receipts
            .values()
            .any(|receipt| receipt.sequence > self.seq || receipt.epoch > self.stream_epoch)
            || state
                .pending
                .as_ref()
                .is_some_and(|pending| !state.receipts.contains_key(&pending.command_id))
        {
            return Err(EconError::Conflict {
                what: "capital command receipt outside economic prefix",
            });
        }
        for (id, owner) in &state.order_owners {
            if state
                .allocation(&owner.allocation_id)
                .is_none_or(|allocation| allocation.strategy != owner.strategy)
                || state.contract_books.get(&owner.contract_id) != Some(&owner.strategy)
                || self
                    .order(id)
                    .is_some_and(|order| order.strategy != owner.strategy)
                || owner
                    .execution_id
                    .as_ref()
                    .is_some_and(|execution| state.execution_consumed_by(execution).is_none())
            {
                return Err(EconError::Conflict {
                    what: "capital order ownership disagrees with order or execution history",
                });
            }
        }
        Ok(())
    }
}

/// Remaining unamortized entry fee of `lot` at another quantity, using the
/// same proportional rule as `Lot::open_entry_fee` and `consume_lots`.
fn open_entry_fee_at(lot: &Lot, qty: Cash) -> Result<Cash> {
    if qty.is_zero() {
        return Ok(Cash::ZERO);
    }
    if lot.entry_fee.is_zero() || qty == lot.delivered {
        return Ok(lot.entry_fee);
    }
    let closed = lot.delivered.checked_sub(qty)?;
    lot.entry_fee.checked_sub(crate::fixed::scale_ratio(
        lot.entry_fee,
        closed.raw(),
        lot.delivered.raw(),
        false,
    )?)
}

impl CapitalPosting {
    fn install_allocation(
        &mut self,
        task: &str,
        spec: &CapitalAllocationSpec,
        allow_additional: bool,
        source_id: Option<&str>,
        unattributed_cost_cut: u64,
    ) {
        let sources = match source_id {
            Some(source) => CapitalPrincipalSources {
                split_in: spec.amount,
                source_allocation_id: Some(source.to_owned()),
                ..Default::default()
            },
            None => CapitalPrincipalSources {
                initial: spec.amount,
                ..Default::default()
            },
        };
        self.update_allocation(CapitalAllocation {
            allocation_id: spec.allocation_id.clone(),
            task_id: task.to_owned(),
            strategy: spec.strategy.clone(),
            principal: spec.amount,
            allow_additional_principal: spec.allow_additional_principal && allow_additional,
            principal_sources: sources,
            revolving: None,
            bound_instrument: spec.pending_symbol.clone(),
            unattributed_cost_cut,
        });
    }

    fn update_allocation(&mut self, allocation: CapitalAllocation) {
        self.affected.insert(allocation.strategy.clone());
        self.allocations
            .insert(allocation.allocation_id.clone(), allocation);
    }
}
