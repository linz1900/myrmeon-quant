//! Move settled inventory between books using the original FIFO lots.
//! A revoked grant cannot authorize trading or choose an exit destination.
use super::*;
use crate::capital::{PositionTransferSource, DESK};

impl EconomicCore {
    pub(super) fn reviewed_exit_source(
        &self,
        grant: &CapitalGrant,
        allocation_id: &str,
        financial_revision: u64,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<&CapitalAllocation> {
        // This one-shot approval is independent of the revoked or expired
        // grant. Its financial revision is consumed by this very posting.
        if grant.desk_source.is_none()
            || !matches!(
                self.config.descriptor.mode,
                Mode::LiveControlled | Mode::Live
            )
            || !self.capital.grant_expired() && grant.contains_time(now_ms)
            || financial_revision != self.financial_revision
            || now_ms >= expires_at_ms
            || expires_at_ms.saturating_sub(now_ms) > CapitalCommand::MAX_EXIT_REVIEW_MS
        {
            return Err(EconError::Conflict {
                what: "desk exit requires an inactive grant and current operator review",
            });
        }
        // Revocation masks active_contract even before the original
        // contract deadline. Never use that as proof of a clean exit.
        let book = self.capital_allocation(allocation_id)?;
        if !self.capital.grant_expired()
            && self.capital.contract(&book.strategy).is_some_and(|c| {
                now_ms < c.expires_at_ms
                    && book
                        .revolving
                        .as_ref()
                        .is_none_or(|r| r.closed_contract_generation < c.generation)
            })
            || !self.desk_exit_orders_clear(Some(&book.strategy))
        {
            return Err(EconError::Conflict {
                what: "desk exit requires closed orders and an inactive contract",
            });
        }
        Ok(book)
    }

    pub(super) fn stage_position_exit(
        &self,
        posting: &mut CapitalPosting,
        command: &CapitalCommand,
        grant: &CapitalGrant,
        now_ms: u64,
    ) -> Result<()> {
        let CapitalAction::ExitPosition {
            allocation_id,
            instrument,
            asset,
            quantity,
            financial_revision,
            expires_at_ms,
            ..
        } = &command.action
        else {
            return Err(EconError::Unsupported("expected an inventory exit"));
        };
        let domain = &self.config.descriptor;
        if domain.mode != Mode::LiveControlled
            || domain.product != Product::Spot
            || !grant.revoked
            || !quantity.is_positive()
            || asset == &self.config.quote
            || self.instrument_base(instrument) != Some(asset)
            || !self.desk_instrument_allowed(grant, instrument)
        {
            return Err(EconError::Conflict {
                what: "inventory exit requires a revoked controlled Spot desk and matching asset",
            });
        }
        let allocation = self.reviewed_exit_source(
            grant,
            allocation_id,
            *financial_revision,
            *expires_at_ms,
            now_ms,
        )?;
        let desk = StrategyId::new(DESK)?;
        if allocation.strategy == desk
            || allocation
                .revolving
                .as_ref()
                .is_none_or(|r| !r.deficit.is_zero())
            || allocation
                .bound_instrument
                .as_ref()
                .is_some_and(|bound| bound != instrument)
        {
            return Err(EconError::Conflict {
                what: "inventory exit source mismatch or deficit",
            });
        }
        // Inventory may remain. A source with a live obligation may not exit.
        // Reuse the original admission proof for an inventory-bearing book.
        self.require_book_settlement(&allocation.strategy, true, true)?;
        let destination = self.ledger.strategy(&desk).ok_or(EconError::NotFound {
            what: "original desk book",
        })?;
        let balance = destination.assets.balance(asset);
        balance.free.checked_add(*quantity)?;
        balance.reserved.checked_add(*quantity)?;
        posting.affected.insert(desk.clone());
        posting.effect = Json::object().set("exit_position", command.to_json());
        self.stage_position_lots(
            posting,
            PositionTransferRecord {
                command_id: command.command_id.clone(),
                instrument: instrument.clone(),
                asset: asset.clone(),
                task_id: allocation.task_id.clone(),
                destination_strategy: desk,
                // The desk never has a managed allocation. This marker is
                // valid only for the original operator exit receipt.
                destination_allocation_id: DESK.to_owned(),
                sources: Vec::with_capacity(1),
            },
            &[PositionTransferSource {
                source_strategy: allocation.strategy.clone(),
                quantity: *quantity,
            }],
        )
    }

    // Snapshot validation must identify the exact operator request. An
    // ordinary transfer can never select the desk as its destination.
    pub(super) fn check_position_exit_receipt(
        &self,
        record: &PositionTransferRecord,
        receipt: &CapitalReceipt,
    ) -> Result<()> {
        let conflict = || EconError::Conflict {
            what: "inventory exit receipt mismatch",
        };
        let original = receipt.effect.get("exit_position").ok_or_else(conflict)?;
        let command = CapitalCommand::from_json(original)?;
        let CapitalAction::ExitPosition {
            allocation_id,
            instrument,
            asset,
            quantity,
            financial_revision,
            ..
        } = &command.action
        else {
            return Err(conflict());
        };
        let [source] = record.sources.as_slice() else {
            return Err(conflict());
        };
        let allocation = self.capital_allocation(allocation_id)?;
        if self.config.descriptor.mode != Mode::LiveControlled
            || self.config.descriptor.product != Product::Spot
            || command.command_id != record.command_id
            || command.to_json() != *original
            || Digest::of_json(original) != receipt.command_digest
            || *financial_revision >= self.financial_revision
            || *instrument != record.instrument
            || *asset != record.asset
            || record.destination_allocation_id != DESK
            || source.source_strategy != allocation.strategy
            || source.quantity != *quantity
            || !quantity.is_positive()
            || record.task_id != allocation.task_id
        {
            return Err(conflict());
        }
        Ok(())
    }

    // A transfer is posted before its Journal ACK. Reconstruct exactly the
    // managed books fenced by stage_position_lots, including a returning desk
    // but excluding a manual source that has no managed allocation.
    pub(super) fn check_pending_position_transfer(&self, last_transfer: u64) -> Result<()> {
        let Some(pending) = &self.capital.pending else {
            return Ok(());
        };
        let conflict = || EconError::Conflict {
            what: "pending position transfer disagrees with its receipt",
        };
        let receipt = self.capital.pending_receipt().ok_or_else(conflict)?;
        if receipt.sequence > last_transfer {
            // A later non-transfer command can have its own pending credits.
            return Ok(());
        }
        let record = self
            .capital
            .position_transfers
            .last()
            .ok_or_else(conflict)?;
        if receipt.sequence != last_transfer
            || pending.command_id != record.command_id
            || self
                .capital
                .receipts
                .values()
                .any(|r| r.sequence > last_transfer)
        {
            return Err(conflict());
        }
        let mut affected = BTreeSet::from([record.destination_strategy.clone()]);
        for source in &record.sources {
            if source.source_strategy.as_str() != DESK {
                affected.insert(source.source_strategy.clone());
            }
        }
        if pending.affected_strategies != affected
            || pending.all_managed
            || !pending.credits.is_empty()
            || pending.returned.is_some()
            || self.capital.pending_position_credit().is_some()
                != (record.destination_strategy.as_str() == DESK)
        {
            return Err(conflict());
        }
        Ok(())
    }

    pub(super) fn stage_position_lots(
        &self,
        posting: &mut CapitalPosting,
        mut record: PositionTransferRecord,
        sources: &[PositionTransferSource],
    ) -> Result<()> {
        let capital = &self.capital;
        let strategy_id = &record.destination_strategy;
        let task_id = &record.task_id;
        let instrument = &record.instrument;
        let asset = &record.asset;
        if let Some(reason) = self.history_dependency(Some(instrument)) {
            return Err(EconError::Unsupported(reason));
        }
        if self
            .ledger
            .strategy(strategy_id)
            .is_some_and(|book| !book.assets.balance(asset).settlement_due.is_zero())
        {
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
        let source_records = &mut record.sources;
        let mut seen_sources = BTreeSet::new();
        for source in sources {
            if self.mixed_claim_book(&source.source_strategy, instrument) {
                return Err(EconError::Conflict { what: "position transfer requires proved claim FIFO" });
            }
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
                    .is_none_or(|book| book.task_id != *task_id || book.revolving.is_none())
            {
                return Err(EconError::Conflict {
                    what: "position transfer source outside approved task",
                });
            }
            let book =
                self.ledger
                    .strategy(&source.source_strategy)
                    .ok_or(EconError::NotFound {
                        what: "position transfer source book",
                    })?;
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
                    crate::fixed::scale_ratio(lot.cost, take.raw(), lot.qty.raw(), false)?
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
        }
        if self.live_claims() {
            self.posted_claims.order_transfer_lots(
                strategy_id,
                instrument,
                asset,
                &mut destination_lots,
            )?;
        } else {
            destination_lots.sort_by_key(|lot| lot.at_ns);
        }
        updated_lots.insert(strategy_id.clone(), destination_lots);
        // Unchanged source allocations are part of the affected set:
        // a pending transfer fences both sides of the movement.
        for source in sources {
            if let Some(allocation) = self
                .capital
                .allocation_for_strategy(&source.source_strategy)
            {
                if !posting.allocations.contains_key(&allocation.allocation_id) {
                    posting.update_allocation(allocation.clone());
                }
            }
        }
        posting.effect = std::mem::replace(&mut posting.effect, Json::Null)
            .set("position_transfer", record.receipt_effect()?);
        posting.position = Some(PositionPosting {
            flows: capital.transferred_basis(&record)?,
            lots: updated_lots,
            record,
        });
        Ok(())
    }
}
