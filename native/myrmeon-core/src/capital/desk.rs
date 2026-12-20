//! Explicit, versioned source authority and the lifetime counters of a revolving book.
//! No defaults are inferred from a strategy name, balance, or older grant.
use super::*;
use crate::ids::{AccountId, AssetId, Mode};

pub(crate) const DESK: &str = "desk-tickets";
const SCHEMA: &str = "myrmeon-desk-principal/1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskPrincipal {
    pub(crate) account: AccountId,
    pub(crate) quote: AssetId,
    pub(crate) mode: Mode,
    by_task: BTreeMap<String, BTreeSet<StrategyId>>,
    pub(crate) rotation_tasks: BTreeSet<String>,
}

impl DeskPrincipal {
    pub(super) fn read(row: &Json, tasks: &BTreeMap<String, CapitalTaskLimit>) -> Result<Self> {
        let invalid = || EconError::InvalidInput("invalid revolving desk authority".into());
        let mut by_task = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let scopes = field(row, "strategies_by_task")?;
        for task in tasks.keys() {
            let mut owners = BTreeSet::new();
            for id in rows(scopes, task)? {
                let owner = StrategyId::new(identifier(id.as_str().ok_or_else(invalid)?)?)?;
                if owner.as_str() == DESK || !seen.insert(owner.clone()) {
                    return Err(invalid());
                }
                owners.insert(owner);
            }
            if owners.is_empty() {
                return Err(invalid());
            }
            by_task.insert(task.clone(), owners);
        }
        let mut rotation_tasks = BTreeSet::new();
        for task in rows(row, "rotation_tasks")? {
            let task = task.as_str().ok_or_else(invalid)?;
            if !tasks.contains_key(task) || !rotation_tasks.insert(task.to_owned()) {
                return Err(invalid());
            }
        }
        let scope = Self {
            account: AccountId::new(row.str_field("account")?)?,
            quote: AssetId::new(row.str_field("settlement_asset")?)?,
            mode: Mode::parse(row.str_field("mode")?)?,
            by_task,
            rotation_tasks,
        };
        if scope.to_json() != *row {
            return Err(invalid());
        }
        Ok(scope)
    }

    pub(super) fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("book", Json::str(DESK))
            .set("venue", Json::str("binance"))
            .set("product", Json::str("SPOT"))
            .set("mode", Json::str(self.mode.as_str()))
            .set("account", Json::str(self.account.as_str()))
            .set("settlement_asset", Json::str(self.quote.as_str()))
            .set("rule", Json::str("REVOLVING"))
            .set(
                "rotation_tasks",
                Json::array(self.rotation_tasks.iter().map(Json::str).collect()),
            )
            .set(
                "strategies_by_task",
                Json::Object(
                    self.by_task
                        .iter()
                        .map(|(task, ids)| {
                            (
                                task.clone(),
                                Json::array(ids.iter().map(|id| Json::str(id.as_str())).collect()),
                            )
                        })
                        .collect(),
                ),
            )
    }

    pub fn matches_account(&self, mode: Mode, account: &str, quote: &str) -> bool {
        self.mode == mode && self.account.as_str() == account && self.quote.as_str() == quote
    }

    pub(crate) fn allows(&self, task: &str, owner: &StrategyId) -> bool {
        self.by_task
            .get(task)
            .is_some_and(|ids| ids.contains(owner))
    }
}

/// Q is still allocation.principal. Confirmed loss stays inside Q forever.
/// Historical profit awards and high water remain on the allocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevolvingBook {
    pub returned: Cash,
    pub loss: Cash,
    pub used_reinvestment: Cash,
    pub returned_reinvestment: Cash,
    pub protected_recovery: Cash,
    pub other_returned: Cash,
    pub net: Cash,
    pub deficit: Cash,
    pub closed_contract_generation: u64,
}

impl RevolvingBook {
    pub(crate) fn to_json(&self) -> Json {
        Json::object()
            .set("returned_principal", cash_json(self.returned))
            .set("principal_loss", cash_json(self.loss))
            .set("used_reinvestment", cash_json(self.used_reinvestment))
            .set(
                "returned_reinvestment",
                cash_json(self.returned_reinvestment),
            )
            .set("protected_recovery", cash_json(self.protected_recovery))
            .set("other_returned", cash_json(self.other_returned))
            .set("net", cash_json(self.net))
            .set("deficit", cash_json(self.deficit))
            .set(
                "closed_contract_generation",
                Json::int(self.closed_contract_generation as i64),
            )
    }

    pub(super) fn read(row: &Json) -> Result<Self> {
        let value = Self {
            returned: cash(row, "returned_principal")?,
            loss: cash(row, "principal_loss")?,
            used_reinvestment: cash(row, "used_reinvestment")?,
            returned_reinvestment: cash(row, "returned_reinvestment")?,
            protected_recovery: cash(row, "protected_recovery")?,
            other_returned: cash(row, "other_returned")?,
            net: cash(row, "net")?,
            deficit: cash(row, "deficit")?,
            closed_contract_generation: row.uint_field("closed_contract_generation")?,
        };
        if value.to_json() != *row
            || [
                value.returned,
                value.loss,
                value.used_reinvestment,
                value.returned_reinvestment,
                value.protected_recovery,
                value.other_returned,
                value.deficit,
            ]
            .iter()
            .any(|v| v.is_negative())
            || value.returned_reinvestment > value.other_returned
        {
            return Err(EconError::InvalidInput(
                "invalid revolving capital counters".into(),
            ));
        }
        Ok(value)
    }
}

impl CapitalAllocation {
    /// Cumulative internal inflow for loss protection with retained profit in equity.
    pub fn net_inflow(&self) -> Result<Cash> {
        self.principal.checked_sub(
            self.revolving
                .as_ref()
                .map_or(Cash::ZERO, |r| r.other_returned),
        )
    }

    pub fn managed_principal(&self) -> Result<Cash> {
        self.principal
            .checked_sub(self.revolving.as_ref().map_or(Cash::ZERO, |r| r.loss))
    }

    pub fn available_reinvestment(&self) -> Result<Cash> {
        let Some(r) = &self.revolving else {
            return Ok(self.reinvested_profit);
        };
        self.reinvested_profit
            .checked_sub(r.used_reinvestment)?
            .checked_sub(r.returned_reinvestment)
    }

    /// Derive the delta from one already deduplicated, native FIFO settlement.
    /// Never reconstruct the loss path from a flat end balance.
    pub(crate) fn after_realization(&self, delta: Cash) -> Result<Option<RevolvingBook>> {
        let Some(mut r) = self.revolving.clone() else {
            return Ok(None);
        };
        let before = r.net;
        r.net = before.checked_add(delta)?;
        let protected_delta = r
            .net
            .min(self.profit_high_water)
            .checked_sub(before.min(self.profit_high_water))?;
        if protected_delta.is_negative() {
            let loss = Cash::ZERO.checked_sub(protected_delta)?;
            let spent = loss.min(self.available_reinvestment()?);
            let principal = loss.checked_sub(spent)?.min(self.managed_principal()?);
            r.used_reinvestment = r.used_reinvestment.checked_add(spent)?;
            r.loss = r.loss.checked_add(principal)?;
            r.deficit = r
                .deficit
                .checked_add(loss.checked_sub(spent)?.checked_sub(principal)?)?;
        } else {
            r.protected_recovery = r.protected_recovery.checked_add(protected_delta)?;
        }
        Ok(Some(r))
    }
}
