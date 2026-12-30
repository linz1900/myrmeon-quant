//! A finalized revert can consume gas without burning any position. Preserve
//! the exact wallet observation until independent attribution is available.
use super::*;

impl EconomicCore {
    fn reverted_fee_identity(&self, receipt: &Json) -> Result<Digest> {
        let invalid = || EconError::Conflict {
            what: "invalid reverted redemption fee evidence",
        };
        let wallet = receipt.str_field("wallet")?;
        let wei = receipt.str_field("fee_wei")?;
        let hash = |key| -> Result<Digest> {
            let raw = receipt
                .str_field(key)?
                .strip_prefix("0x")
                .ok_or_else(invalid)?;
            let parsed = Digest::parse_hex(raw)?;
            if parsed == Digest::ZERO || parsed.hex() != raw {
                return Err(invalid());
            }
            Ok(parsed)
        };
        let tx = hash("tx")?;
        hash("block_hash")?;
        if !self.live_claims()
            || receipt.str_field("status")? != "TRANSACTION_REVERTED"
            || receipt.str_field("fee_payer")? != wallet
            || receipt.str_field("fee_asset")? != "POL"
            || !wei
                .parse::<u128>()
                .is_ok_and(|n| n > 0 && n.to_string() == wei)
            || [
                "outcomes",
                "received_1e6",
                "burned_1e6",
                "strategy",
                "reservation",
            ]
            .iter()
            .any(|key| receipt.get(key).is_some())
        {
            return Err(invalid());
        }
        // Use exactly the successful settlement identity. An observed tx may
        // have only one final outcome for the wallet, across every leg.
        let id = self.redemption_id(
            &Json::object()
                .set("transaction_id", Json::str(tx.hex()))
                .set("wallet", Json::str(wallet)),
        )?;
        if self.applied_redemptions.contains_key(&id) {
            return Err(EconError::DuplicateConflict { key: id.hex() });
        }
        Ok(id)
    }

    pub(in crate::core) fn validate_reverted_fees(&self) -> Result<()> {
        for (id, receipt) in &self.account_observations.reverted_fees {
            if *id != self.reverted_fee_identity(receipt)? {
                return Err(EconError::Conflict {
                    what: "reverted redemption fee identity mismatch",
                });
            }
        }
        Ok(())
    }

    fn install_reverted_fee(&mut self, receipt: &Json, replay: bool) -> Result<bool> {
        let id = self.reverted_fee_identity(receipt)?;
        let fees = &mut self.account_observations.reverted_fees;
        if let Some(previous) = fees.get(&id) {
            if !replay && previous == receipt {
                return Ok(false);
            }
            return Err(EconError::DuplicateConflict { key: id.hex() });
        }
        let revision = self
            .financial_revision
            .checked_add(1)
            .ok_or(EconError::Overflow("reverted redemption fee revision"))?;
        fees.insert(id, receipt.clone());
        self.financial_revision = revision;
        Ok(true)
    }

    pub(in crate::core) fn replay_reverted_fee(&mut self, payload: &Json) -> Result<()> {
        let receipt = payload.get("receipt").ok_or(EconError::NotFound {
            what: "missing reverted redemption receipt",
        })?;
        self.install_reverted_fee(receipt, true)?;
        Ok(())
    }

    /// The trusted adapter verified finality and the payer of this receipt.
    /// Neither a configured transaction nor a reverted call proves ownership.
    pub fn observe_reverted_redemption_fee(
        &mut self,
        receipt: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if logical.timeline_id != self.timeline {
            return Err(EconError::Conflict {
                what: "redemption fee timeline mismatch",
            });
        }
        if !self.install_reverted_fee(receipt, false)? {
            return Ok(false);
        }
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::ReconciliationInstalled,
            Json::object()
                .set("source", Json::str(REVERTED_FEE))
                .set("receipt", receipt.clone()),
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.emit(event);
        Ok(true)
    }
}
