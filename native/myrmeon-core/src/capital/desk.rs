//! Explicit, versioned source authority and the lifetime counters of a revolving book.
//! No defaults are inferred from a strategy name, balance, or older grant.
use super::*;
use crate::ids::{AccountId, AssetId, Mode, Product};

pub(crate) const DESK: &str = "desk-tickets";
const SCHEMA: &str = "myrmeon-desk-principal/1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskPrincipal {
    product: Product,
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
            product: Product::parse(row.str_field("product")?)?,
            account: AccountId::new(row.str_field("account")?)?,
            quote: AssetId::new(row.str_field("settlement_asset")?)?,
            mode: Mode::parse(row.str_field("mode")?)?,
            by_task,
            rotation_tasks,
        };
        if !matches!(scope.product, Product::Spot | Product::PredictionClaim)
            || scope.product == Product::PredictionClaim && scope.quote.as_str() != "pUSD"
            || scope.to_json() != *row {
            return Err(invalid());
        }
        Ok(scope)
    }

    pub(super) fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("book", Json::str(DESK))
            .set("venue", Json::str(self.venue()))
            .set("product", Json::str(self.product.as_str()))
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

    pub(super) fn allows_disabled_limits(&self) -> bool {
        self.product == Product::Spot && matches!(self.mode, Mode::Paper | Mode::LiveControlled)
    }

    pub(super) fn includes_previous(&self, previous: &Self) -> bool {
        let mut expected = previous.clone();
        expected.by_task.clone_from(&self.by_task);
        *self == expected && previous.by_task.len() == self.by_task.len()
            && previous.by_task.iter().all(|(task, ids)| {
                self.by_task.get(task).is_some_and(|next| ids.is_subset(next))
            })
    }

    /// Removing the sole added Task must restore the entire old authority,
    /// including every membership and the exact rotation permissions.
    pub(super) fn added_task_owner(&self, previous: &Self, task: &str) -> Option<&StrategyId> {
        let owners = self.by_task.get(task)?;
        if !matches!(self.mode, Mode::Paper | Mode::LiveControlled) || owners.len() != 1 {
            return None;
        }
        let mut original = self.clone();
        original.by_task.remove(task);
        if &original != previous {
            return None;
        }
        owners.first()
    }

    fn venue(&self) -> &'static str {
        if self.product == Product::PredictionClaim { "polymarket" } else { "binance" }
    }

    pub fn matches_account(&self, mode: Mode, venue: &str, product: Product, account: &str, quote: &str) -> bool {
        self.mode == mode && self.venue() == venue && self.product == product
            && self.account.as_str() == account && self.quote.as_str() == quote
    }

    pub(super) fn admit_new_strategy(&mut self, task: &str, owner: &StrategyId) -> bool {
        owner.as_str() != DESK && !self.by_task.values().any(|ids| ids.contains(owner))
            && self.by_task.get_mut(task).is_some_and(|ids| ids.insert(owner.clone()))
    }

    // Restore a historical review without changing the installed grant.
    pub(super) fn remove_added_strategy(&mut self, task: &str, owner: &StrategyId) -> bool {
        self.by_task.get_mut(task).is_some_and(|ids| ids.len() > 1 && ids.remove(owner))
    }

    pub(crate) fn allows(&self, task: &str, owner: &StrategyId) -> bool {
        self.by_task
            .get(task)
            .is_some_and(|ids| ids.contains(owner))
    }
}

/// Lifetime counters. An impaired principal unit can never be returned as
/// principal again, even when later trades earn back the lost cash.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevolvingBook {
    /// The original contract created an attribution book without a cash transfer.
    /// Persist this independently of the current contract across renewals.
    pub account_free: bool,
    pub returned: Cash,
    pub loss: Cash,
    pub other_returned: Cash,
    pub other_in: Cash,
    pub other_out: Cash,
    /// Received FIFO cost and entry fees already paid out as other cash.
    /// This leaves the cash ledger but was never trading income.
    pub transferred_basis_out: Cash,
    pub net: Cash,
    pub deficit: Cash,
    pub closed_contract_generation: u64,
}

impl RevolvingBook {
    fn other_flow(&self) -> Result<Cash> {
        self.other_in.checked_sub(self.other_out)?.checked_sub(self.other_returned)
    }

    pub(crate) fn loss_and_deficit(&self, principal: Cash) -> Result<(Cash, Cash)> {
        if self.account_free {
            // Realized losses consume the account cash drawn by this strategy.
            // There is no dedicated principal to impair. Unpaid obligations
            // remain actual settlement debts in the asset ledger.
            if !principal.is_zero() {
                return Err(EconError::Conflict { what: "account book has dedicated principal" });
            }
            return Ok((Cash::ZERO, Cash::ZERO));
        }
        let shortfall = self.other_flow()?.checked_add(self.transferred_basis_out)?
            .checked_add(self.net)?.min(Cash::ZERO).checked_neg()?;
        // Existing non-principal value absorbs a loss first. A real negative
        // balance beyond principal remains a liability, not a second charge.
        let loss = self.loss.max(shortfall.min(principal));
        Ok((loss, shortfall.checked_sub(principal)?.max(Cash::ZERO)))
    }

    pub(crate) fn to_json(&self) -> Json {
        let row = if self.transferred_basis_out.is_zero() {
            Json::object()
        } else {
            Json::object().set("transferred_basis_out", cash_json(self.transferred_basis_out))
        };
        let row = if self.account_free { row.set("account_free_v1", Json::Bool(true)) } else { row };
        row.set("returned_principal", cash_json(self.returned))
            .set("principal_loss", cash_json(self.loss))
            .set("other_returned", cash_json(self.other_returned))
            .set("other_in", cash_json(self.other_in))
            .set("other_out", cash_json(self.other_out))
            .set("net", cash_json(self.net))
            .set("deficit", cash_json(self.deficit))
            .set(
                "closed_contract_generation",
                Json::int(self.closed_contract_generation as i64),
            )
    }

    pub(super) fn read(row: &Json) -> Result<Self> {
        let value = Self {
            account_free: row.config_bool("account_free_v1")?.unwrap_or(false),
            returned: cash(row, "returned_principal")?,
            loss: cash(row, "principal_loss")?,
            other_returned: cash(row, "other_returned")?,
            other_in: cash(row, "other_in")?,
            other_out: cash(row, "other_out")?,
            transferred_basis_out: row.get("transferred_basis_out")
                .map(|_| cash(row, "transferred_basis_out")).transpose()?.unwrap_or_default(),
            net: cash(row, "net")?,
            deficit: cash(row, "deficit")?,
            closed_contract_generation: row.uint_field("closed_contract_generation")?,
        };
        if value.to_json() != *row
            || [
                value.returned,
                value.loss,
                value.other_returned,
                value.other_in,
                value.other_out,
                value.transferred_basis_out,
                value.deficit,
            ]
            .iter()
            .any(|v| v.is_negative())
        {
            return Err(EconError::InvalidInput(
                "invalid revolving capital counters".into(),
            ));
        }
        Ok(value)
    }
}

impl CapitalAllocation {
    /// Signed cash transferred in, independent of performance and grant usage.
    pub fn net_inflow(&self) -> Result<Cash> {
        match &self.revolving {
            Some(r) => self.principal.checked_add(r.other_flow()?),
            None => Ok(self.principal),
        }
    }

    pub fn managed_principal(&self) -> Result<Cash> {
        self.principal
            .checked_sub(self.revolving.as_ref().map_or(Cash::ZERO, |r| r.loss))
    }

    /// Non-principal value, including cash received from a peer. It does not
    /// change this book's realized trading result.
    pub fn surplus(&self) -> Result<Cash> {
        let Some(r) = &self.revolving else {
            return Ok(Cash::ZERO);
        };
        Ok(r.net.checked_add(r.other_flow()?)?.checked_add(r.transferred_basis_out)?
            .checked_add(r.loss)?.max(Cash::ZERO))
    }

    /// Legacy books without transfers have cash equal to their trading limit.
    pub fn return_parts(&self, total: Cash) -> Result<(Cash, Cash)> {
        self.settled_return_parts(total, self.managed_principal()?.checked_add(self.surplus()?)?)
    }

    /// Only use after the Core's independent flat cash proof. Transferred
    /// inventory can leave less principal in cash, or bring back more cash
    /// than was ever allocated. Pay ordinary surplus, then recovered cost,
    /// then unconsumed principal. No draw permission comes from this proof.
    pub(crate) fn settled_return_parts(&self, total: Cash, free: Cash) -> Result<(Cash, Cash)> {
        let managed = self.managed_principal()?;
        let other = self.surplus()?.max(free.checked_sub(managed)?).min(total);
        let principal = total.checked_sub(other)?;
        if !total.is_positive() || total > free
            || self.revolving.as_ref().is_none_or(|r| !r.deficit.is_zero())
            || principal > managed
        {
            return Err(EconError::Conflict { what: "transfer exceeds reconciled book cash" });
        }
        Ok((principal, other))
    }

    /// Consume the already deduplicated FIFO result exactly once.
    pub(crate) fn after_realization(&self, delta: Cash) -> Result<Option<RevolvingBook>> {
        let Some(mut r) = self.revolving.clone() else {
            return Ok(None);
        };
        r.net = r.net.checked_add(delta)?;
        (r.loss, r.deficit) = r.loss_and_deficit(self.principal)?;
        Ok(Some(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cash(value: &str) -> Cash {
        Cash::parse(value).unwrap()
    }

    fn book(principal: &str) -> CapitalAllocation {
        CapitalAllocation {
            strategy: StrategyId::new("A").unwrap(),
            allocation_id: "A".into(),
            task_id: "task".into(),
            principal: cash(principal),
            principal_sources: CapitalPrincipalSources { initial: cash(principal), ..Default::default() },
            allow_additional_principal: true,
            revolving: Some(RevolvingBook::default()),
            bound_instrument: None,
            unattributed_cost_cut: 0,
        }
    }

    fn realize(a: &mut CapitalAllocation, delta: &str) {
        a.revolving = a.after_realization(cash(delta)).unwrap();
        *a = CapitalAllocation::from_json(&a.to_json()).unwrap();
    }

    #[test]
    fn realized_order_matters_even_at_the_same_final_balance() {
        let mut earned_first = book("300");
        realize(&mut earned_first, "50");
        realize(&mut earned_first, "-50");
        assert_eq!(earned_first.return_parts(cash("300")).unwrap(), (cash("300"), Cash::ZERO));

        let mut lost_first = book("300");
        realize(&mut lost_first, "-50");
        realize(&mut lost_first, "50");
        assert_eq!(lost_first.return_parts(cash("300")).unwrap(), (cash("250"), cash("50")));
        assert_eq!(lost_first.return_parts(cash("35")).unwrap(), (Cash::ZERO, cash("35")));
        assert_eq!(lost_first.return_parts(cash("60")).unwrap(), (cash("10"), cash("50")));
        assert!(lost_first.return_parts(cash("300.00000001")).is_err());
        assert!(lost_first.return_parts(Cash::ZERO).is_err());
        assert_eq!(lost_first.net_inflow().unwrap(), earned_first.net_inflow().unwrap());
        realize(&mut lost_first, "-60");
        assert_eq!(lost_first.revolving.unwrap().loss, cash("60"));
    }

    #[test]
    fn peer_funding_is_neither_trading_income_nor_returnable_principal() {
        let mut a = book("300");
        realize(&mut a, "50");
        let mut b = book("0");
        a.revolving.as_mut().unwrap().other_out = cash("50");
        b.revolving.as_mut().unwrap().other_in = cash("50");
        assert_eq!(a.surplus().unwrap(), Cash::ZERO);
        assert_eq!(b.revolving.as_ref().unwrap().net, Cash::ZERO);
        assert_eq!(b.return_parts(cash("50")).unwrap(), (Cash::ZERO, cash("50")));
        realize(&mut b, "-10");
        assert_eq!(b.revolving.as_ref().unwrap().loss, Cash::ZERO);
        b.revolving.as_mut().unwrap().other_returned = cash("40");
        assert_eq!(b.net_inflow().unwrap(), cash("10"));
        assert_eq!(b.surplus().unwrap(), Cash::ZERO);
        a.principal = Cash::ZERO;
        a.revolving.as_mut().unwrap().returned = cash("300");
        assert_eq!(a.net_inflow().unwrap(), cash("-50"));
        assert_eq!(a.revolving.unwrap().net, cash("50"));
    }

    #[test]
    fn real_liability_can_clear_but_cannot_release_consumed_limit() {
        let mut a = book("10");
        realize(&mut a, "-12");
        assert_eq!(a.revolving.as_ref().unwrap().deficit, cash("2"));
        assert!(a.return_parts(cash("1")).is_err());
        realize(&mut a, "3");
        assert_eq!(a.revolving.as_ref().unwrap().deficit, Cash::ZERO);
        assert_eq!(a.return_parts(cash("1")).unwrap(), (Cash::ZERO, cash("1")));
        a.principal = cash("20");
        a.principal_sources.added = cash("10");
        realize(&mut a, "1");
        assert_eq!(a.return_parts(cash("12")).unwrap(), (cash("10"), cash("2")));
    }
}
