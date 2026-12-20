//! Durable management protocol for the authority that owns one economic domain.
use crate::{Cash, Digest, EconError, InstrumentId, Json, LogicalOrderId, Result, StrategyId};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
};

mod desk;
pub use desk::{DeskPrincipal, RevolvingBook};
pub(crate) use desk::DESK;

/// Volatile scan state only. The durable schedule, authorization checks and
/// idempotency key always come from the current Core. Bound a scan by the time
/// of its first poll so that a fast sibling cannot extend the round forever.
#[derive(Default)]
pub struct CapitalSettlementCursor {
    through_ms: u64,
    after: Option<(u64, String)>,
}

impl CapitalSettlementCursor {
    pub fn next_due(&mut self, core: &crate::core::EconomicCore, now_ms: u64) -> Option<CapitalCommand> {
        let within_round = self.after.as_ref().and_then(|(due, id)| {
            core.due_capital_settlement_after(now_ms, Some((*due, id.as_str())))
                .filter(|command| matches!(&command.action,
                    CapitalAction::SettleProfit { due_at_ms: Some(at), .. } if *at <= self.through_ms))
        });
        let next = within_round.or_else(|| {
            self.through_ms = now_ms;
            core.due_capital_settlement(now_ms)
        });
        self.after = next.as_ref().and_then(|command| match &command.action {
            CapitalAction::SettleProfit { allocation_id, due_at_ms: Some(at), .. } =>
                Some((*at, allocation_id.clone())),
            _ => None,
        });
        next
    }
}

pub(crate) fn cash(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

pub(crate) fn cash_json(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

pub(crate) fn field<'a>(row: &'a Json, key: &str) -> Result<&'a Json> {
    row.get(key)
        .ok_or_else(|| EconError::InvalidJson(format!("missing {key}")))
}

pub(crate) fn rows<'a>(row: &'a Json, key: &str) -> Result<&'a [Json]> {
    field(row, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| EconError::InvalidJson(format!("invalid {key} array")))
}

pub(crate) fn identifier(value: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(EconError::InvalidInput("invalid capital identifier".into()));
    }
    Ok(value.to_owned())
}

fn reject_extra_fields(value: &Json, expected: &Json) -> Result<()> {
    let fields = value
        .as_object()
        .ok_or_else(|| EconError::InvalidJson("capital object required".into()))?;
    if let Some(key) = fields.keys().find(|key| expected.get(key).is_none()) {
        return Err(EconError::InvalidJson(format!(
            "unsupported capital field {key}"
        )));
    }
    Ok(())
}

pub(crate) fn read_bps(value: &Json, key: &str) -> Result<u16> {
    let bps = value.uint_field(key)?;
    if bps > 10_000 {
        return Err(EconError::InvalidInput(format!("{key} outside 0..=10000")));
    }
    Ok(bps)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalGrantRef {
    pub grant_id: String,
    pub generation: u64,
}

impl CapitalGrantRef {
    pub(crate) fn read(row: &Json) -> Result<Self> {
        let generation = row.uint_field("grant_generation")?;
        if generation == 0 {
            return Err(EconError::InvalidInput(
                "capital grant generation must be positive".into(),
            ));
        }
        Ok(Self {
            grant_id: identifier(row.str_field("grant_id")?)?,
            generation,
        })
    }

    pub(crate) fn write(&self, row: Json) -> Json {
        row.set("grant_id", Json::str(&self.grant_id))
            .set("grant_generation", Json::int(self.generation as i64))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalTaskLimit {
    pub max_principal: Cash,
    pub allow_additional_principal: bool,
    pub max_cumulative_notional: Option<Cash>,
}

impl CapitalTaskLimit {
    fn from_json(row: &Json) -> Result<Self> {
        let value = Self {
            max_principal: cash(row, "max_principal")?,
            allow_additional_principal: row.bool_field("allow_additional_principal")?,
            max_cumulative_notional: row
                .config_str("max_cumulative_notional")?
                .map(Cash::parse)
                .transpose()?,
        };
        if !value.max_principal.is_positive()
            || value.max_cumulative_notional.is_some_and(Cash::is_negative)
        {
            return Err(EconError::InvalidInput(
                "invalid capital task limits".into(),
            ));
        }
        reject_extra_fields(row, &value.to_json())?;
        Ok(value)
    }

    fn to_json(&self) -> Json {
        let row = Json::object()
            .set("max_principal", cash_json(self.max_principal))
            .set(
                "allow_additional_principal",
                Json::Bool(self.allow_additional_principal),
            );
        match self.max_cumulative_notional {
            Some(limit) => row.set("max_cumulative_notional", cash_json(limit)),
            None => row,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalGrant {
    pub grant: CapitalGrantRef,
    pub principal: String,
    pub credential_binding: Digest,
    pub principal_limit: Cash,
    pub expires_at_ms: u64,
    pub task_limits: BTreeMap<String, CapitalTaskLimit>,
    pub max_reinvest_bps: u16,
    /// Empty only in older Journal commands and snapshots.
    pub instruments: BTreeSet<InstrumentId>,
    pub account_liability: CapitalAccountLiability,
    pub revoked: bool,
    pub desk_source: Option<DeskPrincipal>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CapitalAccountLiability {
    #[default]
    AllocatedCapital,
    FullUsdMWallet,
}

impl CapitalAccountLiability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllocatedCapital => "ALLOCATED_CAPITAL",
            Self::FullUsdMWallet => "FULL_USD_M_WALLET",
        }
    }
}

impl Deref for CapitalGrant {
    type Target = CapitalGrantRef;
    fn deref(&self) -> &Self::Target {
        &self.grant
    }
}

impl CapitalGrant {
    pub fn contains_time(&self, now_ms: u64) -> bool {
        !self.revoked && now_ms < self.expires_at_ms
    }

    fn read(row: &Json) -> Result<Self> {
        let task_limits = field(row, "task_limits")?
            .as_object()
            .ok_or_else(|| EconError::InvalidJson("invalid capital task limits".into()))?;
        let task_limits = task_limits
            .iter()
            .map(|(id, rule)| Ok((identifier(id)?, CapitalTaskLimit::from_json(rule)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let routes = row.config_array("instruments")?;
        let instruments = routes
            .into_iter()
            .flatten()
            .map(|value| {
                InstrumentId::new(value.as_str().ok_or_else(|| {
                    EconError::InvalidJson("capital instrument must be a string".into())
                })?)
            })
            .collect::<Result<BTreeSet<_>>>()?;
        if routes.is_some_and(|rows| rows.is_empty() || rows.len() != instruments.len()) {
            return Err(EconError::InvalidInput(
                "capital instruments must be nonempty and unique".into(),
            ));
        }
        let grant = Self {
            grant: CapitalGrantRef::read(row)?,
            principal: identifier(row.str_field("principal")?)?,
            credential_binding: Digest::parse_hex(row.str_field("credential_binding")?)?,
            principal_limit: cash(row, "principal_limit")?,
            expires_at_ms: row.uint_field("expires_at_ms")?,
            desk_source: row.get("principal_source")
                .map(|scope| DeskPrincipal::read(scope, &task_limits)).transpose()?,
            task_limits,
            max_reinvest_bps: read_bps(row, "max_reinvest_bps")?,
            instruments,
            account_liability: match row.config_str("account_liability")? {
                None => CapitalAccountLiability::AllocatedCapital,
                Some("FULL_USD_M_WALLET") => CapitalAccountLiability::FullUsdMWallet,
                _ => return Err(EconError::InvalidInput("unknown capital account liability scope".into())),
            },
            revoked: false,
        };
        if !grant.principal_limit.is_positive()
            || grant.task_limits.is_empty()
            || grant.credential_binding == Digest::default()
        {
            return Err(EconError::InvalidInput(
                "invalid capital grant limits or credential binding".into(),
            ));
        }
        Ok(grant)
    }

    fn write(&self, row: Json) -> Json {
        let row = self
            .grant
            .write(row)
            .set("principal", Json::str(&self.principal))
            .set(
                "credential_binding",
                Json::str(self.credential_binding.hex()),
            )
            .set("principal_limit", cash_json(self.principal_limit))
            .set("expires_at_ms", Json::int(self.expires_at_ms as i64))
            .set("max_reinvest_bps", Json::int(self.max_reinvest_bps.into()))
            .set(
                "task_limits",
                Json::Object(
                    self.task_limits
                        .iter()
                        .map(|(id, rule)| (id.clone(), rule.to_json()))
                        .collect(),
                ),
            );
        let row = match &self.desk_source {
            Some(source) => row.set("principal_source", source.to_json()),
            None => row,
        };
        let row = if self.account_liability == CapitalAccountLiability::FullUsdMWallet {
            row.set("account_liability", Json::str(self.account_liability.as_str()))
        } else { row };
        if self.instruments.is_empty() {
            return row;
        }
        row.set(
            "instruments",
            Json::array(
                self.instruments
                    .iter()
                    .map(|instrument| Json::str(instrument.as_str()))
                    .collect(),
            ),
        )
    }

    pub fn to_json(&self) -> Json {
        self.write(Json::object())
            .set("revoked", Json::Bool(self.revoked))
    }

    pub(crate) fn from_state_json(row: &Json) -> Result<Self> {
        let mut grant = Self::read(row)?;
        grant.revoked = row.bool_field("revoked")?;
        Ok(grant)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapitalContractKind {
    Continuous,
    SingleExecution,
}

impl CapitalContractKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continuous => "CONTINUOUS",
            Self::SingleExecution => "SINGLE_EXECUTION",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalContract {
    pub strategy: StrategyId,
    pub allocation_id: String,
    pub contract_id: String,
    pub generation: u64,
    pub manifest_digest: Digest,
    pub program_digest: Digest,
    pub config_digest: Digest,
    pub definition: Json,
    pub kind: CapitalContractKind,
    pub execution_id: Option<String>,
    pub expires_at_ms: u64,
}

impl CapitalContract {
    pub fn from_json(row: &Json) -> Result<Self> {
        let kind = match row.str_field("kind")? {
            "CONTINUOUS" => CapitalContractKind::Continuous,
            "SINGLE_EXECUTION" => CapitalContractKind::SingleExecution,
            _ => {
                return Err(EconError::InvalidInput(
                    "unknown capital contract kind".into(),
                ))
            }
        };
        let execution_id = match row.get("execution_id") {
            None | Some(Json::Null) => None,
            Some(value) => {
                Some(identifier(value.as_str().ok_or_else(|| {
                    EconError::InvalidJson("invalid execution id".into())
                })?)?)
            }
        };
        let definition = field(row, "definition")?.clone();
        let contract = Self {
            strategy: StrategyId::new(identifier(row.str_field("strategy_id")?)?)?,
            allocation_id: identifier(row.str_field("allocation_id")?)?,
            contract_id: identifier(row.str_field("contract_id")?)?,
            generation: row.uint_field("generation")?,
            manifest_digest: Digest::parse_hex(row.str_field("manifest_digest")?)?,
            program_digest: Digest::parse_hex(row.str_field("program_digest")?)?,
            config_digest: Digest::parse_hex(row.str_field("config_digest")?)?,
            definition,
            kind,
            execution_id,
            expires_at_ms: row.uint_field("expires_at_ms")?,
        };
        if contract.generation == 0
            || contract.definition.as_object().is_none()
            || contract.config_digest != Digest::of_json(&contract.definition)
            || contract.manifest_digest == Digest::default()
            || contract.program_digest == Digest::default()
            || (kind == CapitalContractKind::SingleExecution) != contract.execution_id.is_some()
        {
            return Err(EconError::InvalidInput(
                "capital contract digest, generation or execution binding mismatch".into(),
            ));
        }
        reject_extra_fields(row, &contract.to_json())?;
        Ok(contract)
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("strategy_id", Json::str(self.strategy.as_str()))
            .set("allocation_id", Json::str(&self.allocation_id))
            .set("contract_id", Json::str(&self.contract_id))
            .set("generation", Json::int(self.generation as i64))
            .set("manifest_digest", Json::str(self.manifest_digest.hex()))
            .set("program_digest", Json::str(self.program_digest.hex()))
            .set("config_digest", Json::str(self.config_digest.hex()))
            .set("definition", self.definition.clone())
            .set("kind", Json::str(self.kind.as_str()))
            .set(
                "execution_id",
                self.execution_id
                    .as_ref()
                    .map(Json::str)
                    .unwrap_or(Json::Null),
            )
            .set("expires_at_ms", Json::int(self.expires_at_ms as i64))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalAllocationSpec {
    pub pending_symbol: Option<InstrumentId>,
    pub allocation_id: String,
    pub strategy: StrategyId,
    pub amount: Cash,
    pub allow_additional_principal: bool,
}

impl CapitalAllocationSpec {
    fn read(row: &Json) -> Result<Self> {
        Ok(Self {
            allocation_id: identifier(row.str_field("allocation_id")?)?,
            strategy: StrategyId::new(identifier(row.str_field("strategy_id")?)?)?,
            amount: cash(row, "amount")?,
            pending_symbol: row.config_str("pending_symbol")?.map(InstrumentId::new).transpose()?,
            allow_additional_principal: row.bool_field("allow_additional_principal")?,
        })
    }

    fn write(&self, row: Json) -> Json {
        let row = match &self.pending_symbol {
            Some(id) => row.set("pending_symbol", Json::str(id.as_str())),
            None => row,
        };
        row.set("allocation_id", Json::str(&self.allocation_id))
            .set("strategy_id", Json::str(self.strategy.as_str()))
            .set("amount", cash_json(self.amount))
            .set(
                "allow_additional_principal",
                Json::Bool(self.allow_additional_principal),
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapitalAction {
    Authorize(CapitalGrant),
    Revoke(CapitalGrantRef),
    Allocate {
        grant: CapitalGrantRef,
        task_id: String,
        allocation: CapitalAllocationSpec,
    },
    AddPrincipal {
        grant: CapitalGrantRef,
        allocation_id: String,
        amount: Cash,
    },
    ReturnPrincipal {
        grant: CapitalGrantRef,
        allocation_id: String,
        amount: Cash,
        other_cash: Cash,
    },
    /// A single operator-approved return after loss of funding authority.
    /// Neither destination nor non-principal cash can be supplied by the caller.
    ExitPrincipal {
        grant: CapitalGrantRef,
        allocation_id: String,
        amount: Cash,
        financial_revision: u64,
        expires_at_ms: u64,
    },
    Split {
        grant: CapitalGrantRef,
        source_allocation_id: String,
        allocations: Vec<CapitalAllocationSpec>,
    },
    ActivateContract {
        grant: CapitalGrantRef,
        contract: CapitalContract,
    },
    SetProfitPolicy {
        grant: CapitalGrantRef,
        allocation_id: String,
        reinvest_bps: u16,
        period_ms: Option<u64>,
    },
    SettleProfit {
        grant: CapitalGrantRef,
        allocation_id: String,
        legacy_reinvest_bps: Option<u16>,
        due_at_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalCommand {
    pub command_id: String,
    pub action: CapitalAction,
}

impl CapitalCommand {
    /// Maximum remaining lifetime of a one-shot inactive-grant exit.
    pub const MAX_EXIT_REVIEW_MS: u64 = 60_000;

    /// Shared by Live desk intake and replay. Never stage symbol registration,
    /// contract activation or profit scheduling on a principal-only grant.
    pub fn is_desk_principal_action(&self) -> bool {
        match &self.action {
            CapitalAction::Authorize(grant) => grant.max_reinvest_bps == 0 && grant.desk_source.is_some(),
            CapitalAction::Revoke(_) | CapitalAction::AddPrincipal { .. }
            | CapitalAction::ExitPrincipal { .. } => true,
            CapitalAction::Allocate { allocation, .. } => allocation.pending_symbol.is_none(),
            CapitalAction::ReturnPrincipal { other_cash, .. } => other_cash.is_zero(),
            CapitalAction::Split { allocations, .. } => allocations.len() == 2
                && allocations.iter().all(|a| a.pending_symbol.is_none() && a.strategy.as_str() != DESK),
            _ => false,
        }
    }

    pub fn grant_ref(&self) -> &CapitalGrantRef {
        match &self.action {
            CapitalAction::Authorize(grant) => &grant.grant,
            CapitalAction::Revoke(grant)
            | CapitalAction::Allocate { grant, .. }
            | CapitalAction::AddPrincipal { grant, .. }
            | CapitalAction::ReturnPrincipal { grant, .. }
            | CapitalAction::ExitPrincipal { grant, .. }
            | CapitalAction::Split { grant, .. }
            | CapitalAction::ActivateContract { grant, .. }
            | CapitalAction::SetProfitPolicy { grant, .. }
            | CapitalAction::SettleProfit { grant, .. } => grant,
        }
    }

    pub fn is_operator_command(&self) -> bool {
        matches!(
            self.action,
            CapitalAction::Authorize(_) | CapitalAction::Revoke(_) | CapitalAction::ExitPrincipal { .. }
        )
    }

    pub fn from_json(row: &Json) -> Result<Self> {
        let grant = CapitalGrantRef::read(row)?;
        let action = match row.str_field("action")? {
            "AUTHORIZE" => CapitalAction::Authorize(CapitalGrant::read(row)?),
            "REVOKE" => CapitalAction::Revoke(grant),
            "ALLOCATE" => CapitalAction::Allocate {
                grant,
                task_id: identifier(row.str_field("task_id")?)?,
                allocation: CapitalAllocationSpec::read(row)?,
            },
            "ADD_PRINCIPAL" => CapitalAction::AddPrincipal {
                grant,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                amount: cash(row, "amount")?,
            },
            "RETURN_PRINCIPAL" => CapitalAction::ReturnPrincipal {
                grant,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                amount: cash(row, "amount")?,
                other_cash: cash(row, "other_cash")?,
            },
            "EXIT_PRINCIPAL" => CapitalAction::ExitPrincipal {
                grant,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                amount: cash(row, "amount")?,
                financial_revision: row.uint_field("financial_revision")?,
                expires_at_ms: row.uint_field("expires_at_ms")?,
            },
            "SPLIT" => CapitalAction::Split {
                grant,
                source_allocation_id: identifier(row.str_field("source_allocation_id")?)?,
                allocations: rows(row, "allocations")?
                    .iter()
                    .map(|row| {
                        let spec = CapitalAllocationSpec::read(row)?;
                        reject_extra_fields(row, &spec.write(Json::object()))?;
                        Ok(spec)
                    })
                    .collect::<Result<_>>()?,
            },
            "ACTIVATE_CONTRACT" => CapitalAction::ActivateContract {
                grant,
                contract: CapitalContract::from_json(field(row, "contract")?)?,
            },
            "SETTLE_PROFIT" => CapitalAction::SettleProfit {
                grant,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                legacy_reinvest_bps: row
                    .get("reinvest_bps")
                    .map(|_| read_bps(row, "reinvest_bps"))
                    .transpose()?,
                due_at_ms: optional_positive_ms(row, "due_at_ms")?,
            },
            "SET_PROFIT_POLICY" => CapitalAction::SetProfitPolicy {
                grant,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                reinvest_bps: read_bps(row, "reinvest_bps")?,
                period_ms: optional_positive_ms(row, "period_ms")?,
            },
            _ => return Err(EconError::InvalidInput("unknown capital action".into())),
        };
        let command = Self {
            command_id: identifier(row.str_field("command_id")?)?,
            action,
        };
        reject_extra_fields(row, &command.to_json())?;
        Ok(command)
    }

    pub fn to_json(&self) -> Json {
        let row = self
            .grant_ref()
            .write(Json::object())
            .set("command_id", Json::str(&self.command_id));
        match &self.action {
            CapitalAction::Authorize(grant) => {
                grant.write(row).set("action", Json::str("AUTHORIZE"))
            }
            CapitalAction::Revoke(_) => row.set("action", Json::str("REVOKE")),
            CapitalAction::Allocate {
                task_id,
                allocation,
                ..
            } => allocation
                .write(row)
                .set("action", Json::str("ALLOCATE"))
                .set("task_id", Json::str(task_id)),
            CapitalAction::AddPrincipal {
                allocation_id,
                amount,
                ..
            } => row
                .set("action", Json::str("ADD_PRINCIPAL"))
                .set("allocation_id", Json::str(allocation_id))
                .set("amount", cash_json(*amount)),
            CapitalAction::ReturnPrincipal { allocation_id, amount, other_cash, .. } => row
                .set("action", Json::str("RETURN_PRINCIPAL"))
                .set("allocation_id", Json::str(allocation_id))
                .set("amount", cash_json(*amount))
                .set("other_cash", cash_json(*other_cash)),
            CapitalAction::ExitPrincipal {
                allocation_id, amount, financial_revision, expires_at_ms, ..
            } => row
                .set("action", Json::str("EXIT_PRINCIPAL"))
                .set("allocation_id", Json::str(allocation_id))
                .set("amount", cash_json(*amount))
                .set("financial_revision", Json::int(*financial_revision as i64))
                .set("expires_at_ms", Json::int(*expires_at_ms as i64)),
            CapitalAction::Split {
                source_allocation_id,
                allocations,
                ..
            } => row
                .set("action", Json::str("SPLIT"))
                .set("source_allocation_id", Json::str(source_allocation_id))
                .set(
                    "allocations",
                    Json::array(
                        allocations
                            .iter()
                            .map(|spec| spec.write(Json::object()))
                            .collect(),
                    ),
                ),
            CapitalAction::ActivateContract { contract, .. } => row
                .set("action", Json::str("ACTIVATE_CONTRACT"))
                .set("contract", contract.to_json()),
            CapitalAction::SettleProfit {
                allocation_id,
                legacy_reinvest_bps,
                due_at_ms,
                ..
            } => {
                let mut row = row
                    .set("action", Json::str("SETTLE_PROFIT"))
                    .set("allocation_id", Json::str(allocation_id));
                if let Some(bps) = legacy_reinvest_bps {
                    row = row.set("reinvest_bps", Json::int((*bps).into()));
                }
                if let Some(due) = due_at_ms {
                    row = row.set("due_at_ms", Json::int(*due as i64));
                }
                row
            }
            CapitalAction::SetProfitPolicy {
                allocation_id,
                reinvest_bps,
                period_ms,
                ..
            } => {
                let row = row
                    .set("action", Json::str("SET_PROFIT_POLICY"))
                    .set("allocation_id", Json::str(allocation_id))
                    .set("reinvest_bps", Json::int((*reinvest_bps).into()));
                match period_ms {
                    Some(period) => row.set("period_ms", Json::int(*period as i64)),
                    None => row,
                }
            }
        }
    }
}

fn optional_positive_ms(row: &Json, key: &str) -> Result<Option<u64>> {
    row.config_integer_in(key, 1, i64::MAX)
        .map(|value| value.map(|n| n as u64))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalReceipt {
    pub command_id: String,
    pub command_digest: Digest,
    pub epoch: u64,
    pub sequence: u64,
    pub event_id: Digest,
    pub effect: Json,
}

impl CapitalReceipt {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("command_id", Json::str(&self.command_id))
            .set("command_digest", Json::str(self.command_digest.hex()))
            .set("epoch", Json::int(self.epoch as i64))
            .set("sequence", Json::int(self.sequence as i64))
            .set("event_id", Json::str(self.event_id.hex()))
            .set("effect", self.effect.clone())
    }

    pub fn from_json(row: &Json) -> Result<Self> {
        Ok(Self {
            command_id: identifier(row.str_field("command_id")?)?,
            command_digest: Digest::parse_hex(row.str_field("command_digest")?)?,
            epoch: row.uint_field("epoch")?,
            sequence: row.uint_field("sequence")?,
            event_id: Digest::parse_hex(row.str_field("event_id")?)?,
            effect: field(row, "effect")?.clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapitalSubmission {
    Pending(CapitalReceipt),
    Durable(CapitalReceipt),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalAllocation {
    pub allocation_id: String,
    pub task_id: String,
    pub strategy: StrategyId,
    pub principal: Cash,
    pub allow_additional_principal: bool,
    pub reinvested_profit: Cash,
    pub retained_profit: Cash,
    pub profit_high_water: Cash,
    pub settlement_sequence: u64,
    pub principal_sources: Option<CapitalPrincipalSources>,
    pub revolving: Option<RevolvingBook>,
    pub profit_policy: Option<CapitalProfitPolicy>,
    pub bound_instrument: Option<InstrumentId>,
    pub(crate) unattributed_cost_cut: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapitalPrincipalSources {
    pub initial: Cash,
    pub added: Cash,
    pub split_in: Cash,
    pub split_out: Cash,
    pub source_allocation_id: Option<String>,
}

impl CapitalPrincipalSources {
    fn to_json(&self) -> Json {
        let row = Json::object()
            .set("initial", cash_json(self.initial))
            .set("added", cash_json(self.added))
            .set("split_in", cash_json(self.split_in))
            .set("split_out", cash_json(self.split_out));
        match &self.source_allocation_id {
            Some(id) => row.set("source_allocation_id", Json::str(id)),
            None => row,
        }
    }

    fn from_json(row: &Json) -> Result<Self> {
        Ok(Self {
            initial: cash(row, "initial")?,
            added: cash(row, "added")?,
            split_in: cash(row, "split_in")?,
            split_out: cash(row, "split_out")?,
            source_allocation_id: row
                .config_str("source_allocation_id")?
                .map(identifier)
                .transpose()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapitalProfitPolicy {
    pub reinvest_bps: u16,
    pub period_ms: Option<u64>,
    pub next_due_ms: Option<u64>,
}

impl CapitalProfitPolicy {
    fn to_json(self) -> Json {
        let mut row = Json::object().set("reinvest_bps", Json::int(self.reinvest_bps.into()));
        if let Some(period) = self.period_ms {
            row = row.set("period_ms", Json::int(period as i64));
        }
        if let Some(due) = self.next_due_ms {
            row = row.set("next_due_ms", Json::int(due as i64));
        }
        row
    }

    fn from_json(row: &Json) -> Result<Self> {
        let period_ms = optional_positive_ms(row, "period_ms")?;
        let next_due_ms = optional_positive_ms(row, "next_due_ms")?;
        if period_ms.is_some() != next_due_ms.is_some() {
            return Err(EconError::Conflict {
                what: "capital profit schedule has no matching period or due time",
            });
        }
        Ok(Self {
            reinvest_bps: read_bps(row, "reinvest_bps")?,
            period_ms,
            next_due_ms,
        })
    }
}

impl CapitalAllocation {
    pub fn trading_limit(&self) -> Result<Cash> {
        if self.revolving.as_ref().is_some_and(|r| r.deficit.is_positive()) {
            return Ok(Cash::ZERO);
        }
        self.managed_principal()?.checked_add(self.available_reinvestment()?)
    }

    pub fn to_json(&self) -> Json {
        let mut row = self.legacy_json();
        if let Some(book) = &self.revolving {
            row = row.set("revolving", book.to_json());
        }
        if let Some(sources) = &self.principal_sources {
            row = row.set("principal_sources", sources.to_json());
        }
        if let Some(policy) = self.profit_policy {
            row = row.set("profit_policy", policy.to_json());
        }
        if let Some(instrument) = &self.bound_instrument {
            row = row.set("instrument", Json::str(instrument.as_str()));
        }
        if let Some(cut) = self.unattributed_cost_cut {
            row = row.set("unattributed_cost_cut", Json::int(cut as i64));
        }
        row
    }

    pub(crate) fn legacy_json(&self) -> Json {
        Json::object()
            .set("allocation_id", Json::str(&self.allocation_id))
            .set("task_id", Json::str(&self.task_id))
            .set("strategy_id", Json::str(self.strategy.as_str()))
            .set("principal", cash_json(self.principal))
            .set(
                "allow_additional_principal",
                Json::Bool(self.allow_additional_principal),
            )
            .set("reinvested_profit", cash_json(self.reinvested_profit))
            .set("retained_profit", cash_json(self.retained_profit))
            .set("profit_high_water", cash_json(self.profit_high_water))
            .set(
                "settlement_sequence",
                Json::int(self.settlement_sequence as i64),
            )
    }

    fn from_json(row: &Json) -> Result<Self> {
        Ok(Self {
            allocation_id: identifier(row.str_field("allocation_id")?)?,
            task_id: identifier(row.str_field("task_id")?)?,
            strategy: StrategyId::new(identifier(row.str_field("strategy_id")?)?)?,
            principal: cash(row, "principal")?,
            allow_additional_principal: row.bool_field("allow_additional_principal")?,
            reinvested_profit: cash(row, "reinvested_profit")?,
            retained_profit: cash(row, "retained_profit")?,
            profit_high_water: cash(row, "profit_high_water")?,
            settlement_sequence: row.uint_field("settlement_sequence")?,
            revolving: row.get("revolving").map(RevolvingBook::read).transpose()?,
            principal_sources: row
                .get("principal_sources")
                .map(CapitalPrincipalSources::from_json)
                .transpose()?,
            profit_policy: row
                .get("profit_policy")
                .map(CapitalProfitPolicy::from_json)
                .transpose()?,
            bound_instrument: row
                .config_str("instrument")?
                .map(InstrumentId::new)
                .transpose()?,
            unattributed_cost_cut: row
                .config_integer_in("unattributed_cost_cut", 0, i64::MAX)?
                .map(|n| n as u64),
        })
    }
}

/// Historical order ownership remains available after the contract or grant ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalOrderOwnership {
    pub grant: CapitalGrantRef,
    pub strategy: StrategyId,
    pub allocation_id: String,
    pub contract_id: String,
    pub generation: u64,
    pub execution_id: Option<String>,
}

impl CapitalOrderOwnership {
    pub fn to_json(&self) -> Json {
        self.grant
            .write(Json::object())
            .set("strategy_id", Json::str(self.strategy.as_str()))
            .set("allocation_id", Json::str(&self.allocation_id))
            .set("contract_id", Json::str(&self.contract_id))
            .set("generation", Json::int(self.generation as i64))
            .set(
                "execution_id",
                self.execution_id
                    .as_ref()
                    .map(Json::str)
                    .unwrap_or(Json::Null),
            )
    }

    pub(crate) fn from_json(row: &Json) -> Result<Self> {
        Ok(Self {
            grant: CapitalGrantRef::read(row)?,
            strategy: StrategyId::new(identifier(row.str_field("strategy_id")?)?)?,
            allocation_id: identifier(row.str_field("allocation_id")?)?,
            contract_id: identifier(row.str_field("contract_id")?)?,
            generation: row.uint_field("generation")?,
            execution_id: match field(row, "execution_id")? {
                Json::Null => None,
                value => Some(identifier(value.as_str().ok_or_else(|| {
                    EconError::InvalidJson("invalid execution id".into())
                })?)?),
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingCapital {
    pub command_id: String,
    pub affected_strategies: BTreeSet<StrategyId>,
    pub all_managed: bool,
    pub credits: BTreeMap<StrategyId, Cash>,
    pub returned: Option<(String, Cash)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapitalState {
    pub(crate) grant: Option<CapitalGrant>,
    pub(crate) committed_principal: Cash,
    pub(crate) task_committed: BTreeMap<String, Cash>,
    pub(crate) allocations: BTreeMap<String, CapitalAllocation>,
    pub(crate) books: BTreeMap<StrategyId, String>,
    pub(crate) contracts: BTreeMap<StrategyId, (CapitalGrantRef, CapitalContract)>,
    pub(crate) contract_books: BTreeMap<String, StrategyId>,
    pub(crate) executions: BTreeMap<String, Option<String>>,
    pub(crate) order_owners: BTreeMap<LogicalOrderId, CapitalOrderOwnership>,
    pub(crate) receipts: BTreeMap<String, CapitalReceipt>,
    /// Derived from durable allocation policy. Earliest due is available without a scan.
    pub(crate) settlement_due: BTreeSet<(u64, String)>,
    pub(crate) pending: Option<PendingCapital>,
}

impl CapitalState {
    /// Only a desk return or split can remove the last principal unit. Both
    /// require a flat, reconciled book and close its contract generation.
    /// Preserve the durable policy and phase. A later deposit reindexes the
    /// original due time, so the usual single overdue settlement can advance it.
    pub(crate) fn scheduled_settlement(&self, book: &CapitalAllocation) -> Option<u64> {
        let due = book.profit_policy?.next_due_ms?;
        if let (Some(r), Some(src)) = (&book.revolving, &book.principal_sources) {
            if book.principal.is_zero()
                && (r.returned.is_positive() || src.split_out.is_positive())
                && r.loss.is_zero()
                && r.deficit.is_zero()
                && r.protected_recovery.is_zero()
                && r.used_reinvestment.is_zero()
                && book.reinvested_profit == r.returned_reinvestment
                && book.retained_profit.is_zero()
                && r.net == book.profit_high_water
                && self.contract(&book.strategy).map_or(0, |c| c.generation)
                    == r.closed_contract_generation
            {
                return None;
            }
        }
        Some(due)
    }

    pub fn grant(&self) -> Option<&CapitalGrant> {
        self.grant.as_ref()
    }

    /// Durable grant identity for delegation. A pending grant change fences
    /// every task, but a posting to a single book does not replace the grant.
    pub fn confirmed_grant(&self) -> Option<&CapitalGrant> {
        if self.pending.as_ref().is_some_and(|pending| pending.all_managed) {
            return None;
        }
        self.grant().filter(|grant| !grant.revoked)
    }

    pub fn remaining_principal(&self) -> Cash {
        self.grant.as_ref().map_or(Cash::ZERO, |grant| {
            Cash::from_raw(
                grant
                    .principal_limit
                    .raw()
                    .saturating_sub(self.committed_principal.raw())
                    .saturating_sub(self.pending_return(None).raw())
                    .max(0),
            )
        })
    }

    fn pending_return(&self, task: Option<&str>) -> Cash {
        self.pending.as_ref().and_then(|p| p.returned.as_ref())
            .filter(|(id, _)| task.is_none_or(|t| id == t))
            .map_or(Cash::ZERO, |(_, amount)| *amount)
    }

    /// A zero entry retains task history even after a full principal return.
    pub fn committed_task_principal(&self, id: &str) -> Option<Cash> {
        self.task_committed.get(id).copied()
    }

    pub fn remaining_task_principal(&self, id: &str) -> Option<Cash> {
        let limit = self.grant()?.task_limits.get(id)?.max_principal;
        let used = self.task_committed.get(id).copied().unwrap_or_default();
        Some(Cash::from_raw(limit.raw().saturating_sub(used.raw())
            .saturating_sub(self.pending_return(Some(id)).raw()).max(0)))
    }

    pub fn allocation(&self, id: &str) -> Option<&CapitalAllocation> {
        self.allocations.get(id)
    }

    pub fn allocation_for_strategy(&self, strategy: &StrategyId) -> Option<&CapitalAllocation> {
        self.books.get(strategy).and_then(|id| self.allocation(id))
    }

    pub fn allocations(&self) -> impl Iterator<Item = &CapitalAllocation> {
        self.allocations.values()
    }

    pub fn contract(&self, strategy: &StrategyId) -> Option<&CapitalContract> {
        self.contracts.get(strategy).map(|(_, contract)| contract)
    }

    pub fn contracts(&self) -> impl Iterator<Item = &CapitalContract> {
        self.contracts.values().map(|(_, contract)| contract)
    }

    pub fn active_contract(&self, strategy: &StrategyId, now_ms: u64) -> Option<&CapitalContract> {
        let contract = self.confirmed_contract(strategy)?;
        let allocation = self.allocation(&contract.allocation_id)?;
        (self.task_commitment_covered(&allocation.task_id)
            && self.grant.as_ref()?.contains_time(now_ms) && now_ms < contract.expires_at_ms)
            .then_some(contract)
    }

    pub(crate) fn task_commitment_covered(&self, task: &str) -> bool {
        self.grant.as_ref().and_then(|grant| grant.task_limits.get(task)).is_some_and(|limit|
            self.task_committed.get(task).is_none_or(|committed| *committed <= limit.max_principal))
    }

    pub fn execution_consumed_by(&self, execution_id: &str) -> Option<&str> {
        self.executions.get(execution_id)?.as_deref()
    }

    pub fn order_owner(&self, order_id: &LogicalOrderId) -> Option<&CapitalOrderOwnership> {
        self.order_owners.get(order_id)
    }

    pub fn receipt(&self, command_id: &str) -> Option<&CapitalReceipt> {
        self.receipts.get(command_id)
    }

    pub fn pending_receipt(&self) -> Option<&CapitalReceipt> {
        self.receipt(&self.pending.as_ref()?.command_id)
    }

    /// Durable, non-revoked identity only. New exposure still requires active_contract.
    pub fn confirmed_contract(&self, strategy: &StrategyId) -> Option<&CapitalContract> {
        if self.pending.as_ref().is_some_and(|pending| {
            pending.all_managed || pending.affected_strategies.contains(strategy)
        }) {
            return None;
        }
        let (bound_grant, contract) = self.contracts.get(strategy)?;
        let grant = self.grant.as_ref()?;
        if self.allocation(&contract.allocation_id)?.revolving.as_ref()
            .is_some_and(|r| r.closed_contract_generation >= contract.generation) {
            return None;
        }
        (!grant.revoked && &grant.grant == bound_grant).then_some(contract)
    }

    pub(crate) fn order_ownership(&self, strategy: &StrategyId) -> Option<CapitalOrderOwnership> {
        let contract = self.confirmed_contract(strategy)?;
        Some(CapitalOrderOwnership {
            grant: self.grant.as_ref()?.grant.clone(),
            strategy: strategy.clone(),
            allocation_id: contract.allocation_id.clone(),
            contract_id: contract.contract_id.clone(),
            generation: contract.generation,
            execution_id: contract.execution_id.clone(),
        })
    }

    pub(crate) fn turnover_task_for_strategy(&self, strategy: &StrategyId) -> Option<(&str, Cash)> {
        let task = &self.allocation_for_strategy(strategy)?.task_id;
        let limit = self
            .grant
            .as_ref()?
            .task_limits
            .get(task)?
            .max_cumulative_notional?;
        Some((task, limit))
    }

    pub(crate) fn belongs_to_task(&self, strategy: &StrategyId, task: &str) -> bool {
        self.allocation_for_strategy(strategy)
            .is_some_and(|allocation| allocation.task_id == task)
    }

    pub fn to_json(&self) -> Json {
        let mut row = Json::object();
        if let Some(grant) = self.grant().filter(|g| g.desk_source.is_some()) {
            row = row.set("pending_return_principal", cash_json(self.pending_return(None)));
            row = row.set("task_remaining", Json::Object(grant.task_limits.keys().map(|id|
                (id.clone(), cash_json(self.remaining_task_principal(id).expect("approved task")))).collect()));
        }
        row.set(
                "grant",
                self.grant
                    .as_ref()
                    .map(CapitalGrant::to_json)
                    .unwrap_or(Json::Null),
            )
            .set("allocated_principal", cash_json(self.committed_principal))
            .set("remaining_principal", cash_json(self.remaining_principal()))
            .set(
                "task_committed",
                Json::Object(
                    self.task_committed
                        .iter()
                        .map(|(task, amount)| (task.clone(), cash_json(*amount)))
                        .collect(),
                ),
            )
            .set(
                "allocations",
                Json::array(
                    self.allocations
                        .values()
                        .map(CapitalAllocation::to_json)
                        .collect(),
                ),
            )
            .set(
                "contracts",
                Json::array(
                    self.contracts
                        .values()
                        .map(|(grant, contract)| grant.write(contract.to_json()))
                        .collect(),
                ),
            )
            .set(
                "pending",
                self.pending_receipt()
                    .map(CapitalReceipt::to_json)
                    .unwrap_or(Json::Null),
            )
    }

    pub(crate) fn to_state_json(&self) -> Json {
        let pending = self
            .pending
            .as_ref()
            .map(|pending| {
                Json::object()
                    .set("command_id", Json::str(&pending.command_id))
                    .set("all_managed", Json::Bool(pending.all_managed))
                    .set(
                        "affected_strategies",
                        Json::array(
                            pending
                                .affected_strategies
                                .iter()
                                .map(|id| Json::str(id.as_str()))
                                .collect(),
                        ),
                    )
            })
            .unwrap_or(Json::Null);
        self.to_json()
            .set("schema", Json::str(if self.grant().is_some_and(|g| g.desk_source.is_some()) {
                "myrmeon-capital-state/2"
            } else { "myrmeon-capital-state/1" }))
            .set("pending", pending)
            .set(
                "contract_books",
                Json::Object(
                    self.contract_books
                        .iter()
                        .map(|(id, owner)| (id.clone(), Json::str(owner.as_str())))
                        .collect(),
                ),
            )
            .set(
                "receipts",
                Json::array(
                    self.receipts
                        .values()
                        .map(CapitalReceipt::to_json)
                        .collect(),
                ),
            )
            .set(
                "executions",
                Json::Object(
                    self.executions
                        .iter()
                        .map(|(id, decision)| {
                            (
                                id.clone(),
                                decision.as_ref().map(Json::str).unwrap_or(Json::Null),
                            )
                        })
                        .collect(),
                ),
            )
            .set(
                "order_owners",
                Json::array(
                    self.order_owners
                        .iter()
                        .map(|(id, owner)| owner.to_json().set("order_id", Json::str(id.hex())))
                        .collect(),
                ),
            )
    }

    pub(crate) fn from_state_json(value: &Json) -> Result<Self> {
        let schema = value.str_field("schema")?;
        if !matches!(schema, "myrmeon-capital-state/1" | "myrmeon-capital-state/2") {
            return Err(EconError::Unsupported("capital state schema"));
        }
        let mut state = Self {
            grant: match field(value, "grant")? {
                Json::Null => None,
                row => Some(CapitalGrant::from_state_json(row)?),
            },
            committed_principal: cash(value, "allocated_principal")?,
            ..Self::default()
        };
        let task_committed = field(value, "task_committed")?
            .as_object()
            .ok_or_else(|| EconError::InvalidJson("invalid task principal totals".into()))?;
        for task in task_committed.keys() {
            state.task_committed.insert(
                identifier(task)?,
                cash(field(value, "task_committed")?, task)?,
            );
        }
        for row in rows(value, "allocations")? {
            let allocation = CapitalAllocation::from_json(row)?;
            if state
                .books
                .insert(
                    allocation.strategy.clone(),
                    allocation.allocation_id.clone(),
                )
                .is_some()
                || state
                    .allocations
                    .insert(allocation.allocation_id.clone(), allocation)
                    .is_some()
            {
                return Err(EconError::Conflict {
                    what: "duplicate capital allocation",
                });
            }
        }
        for row in rows(value, "contracts")? {
            let grant = CapitalGrantRef::read(row)?;
            let mut definition = row.clone();
            if let Json::Object(fields) = &mut definition {
                fields.remove("grant_id");
                fields.remove("grant_generation");
            }
            let contract = CapitalContract::from_json(&definition)?;
            if state
                .contracts
                .insert(contract.strategy.clone(), (grant, contract))
                .is_some()
            {
                return Err(EconError::Conflict {
                    what: "duplicate capital contract",
                });
            }
        }
        // Restore the same derived queue only after contract generations are known.
        for allocation in state.allocations.values() {
            if let Some(due) = state.scheduled_settlement(allocation) {
                state.settlement_due.insert((due, allocation.allocation_id.clone()));
            }
        }
        let contract_books = field(value, "contract_books")?.as_object().ok_or_else(|| {
            EconError::InvalidJson("invalid historical contract book index".into())
        })?;
        for (id, owner) in contract_books {
            let owner = owner
                .as_str()
                .ok_or_else(|| EconError::InvalidJson("invalid historical contract book".into()))?;
            state
                .contract_books
                .insert(identifier(id)?, StrategyId::new(identifier(owner)?)?);
        }
        for row in rows(value, "receipts")? {
            let receipt = CapitalReceipt::from_json(row)?;
            if state
                .receipts
                .insert(receipt.command_id.clone(), receipt)
                .is_some()
            {
                return Err(EconError::Conflict {
                    what: "duplicate capital receipt",
                });
            }
        }
        let executions = field(value, "executions")?
            .as_object()
            .ok_or_else(|| EconError::InvalidJson("invalid capital executions".into()))?;
        for (id, row) in executions {
            let decision = match row {
                Json::Null => None,
                value => Some(
                    value
                        .as_str()
                        .ok_or_else(|| EconError::InvalidJson("invalid execution decision".into()))?
                        .to_owned(),
                ),
            };
            state.executions.insert(identifier(id)?, decision);
        }
        for row in rows(value, "order_owners")? {
            let order = LogicalOrderId(Digest::parse_hex(row.str_field("order_id")?)?);
            if state
                .order_owners
                .insert(order, CapitalOrderOwnership::from_json(row)?)
                .is_some()
            {
                return Err(EconError::Conflict {
                    what: "duplicate capital order ownership",
                });
            }
        }
        if let row @ Json::Object(_) = field(value, "pending")? {
            let affected_strategies =
                rows(row, "affected_strategies")?
                    .iter()
                    .map(|value| {
                        StrategyId::new(value.as_str().ok_or_else(|| {
                            EconError::InvalidJson("invalid pending strategy".into())
                        })?)
                    })
                    .collect::<Result<BTreeSet<_>>>()?;
            let command_id = identifier(row.str_field("command_id")?)?;
            let mut credits = BTreeMap::new();
            let mut returned = None;
            if schema == "myrmeon-capital-state/2" {
                let effect = &state.receipt(&command_id)
                    .ok_or(EconError::InvalidJson("unknown pending receipt".into()))?.effect;
                for credit in rows(effect, "credits")? {
                    let owner = StrategyId::new(credit.str_field("book")?)?;
                    let amount = cash(credit, "amount")?;
                    if !amount.is_positive() || credits.insert(owner, amount).is_some() {
                        return Err(EconError::InvalidJson("invalid pending capital credit".into()));
                    }
                }
                if effect.get("returned_principal").is_some() {
                    returned = Some((identifier(effect.str_field("task_id")?)?, cash(effect,"returned_principal")?));
                }
            }
            state.pending = Some(PendingCapital {
                command_id,
                credits,
                returned,
                affected_strategies,
                all_managed: row.bool_field("all_managed")?,
            });
        }
        if state.grant().is_some_and(|g| g.desk_source.is_some()) != (schema == "myrmeon-capital-state/2")
            || schema == "myrmeon-capital-state/2" && state.to_state_json() != *value {
            return Err(EconError::InvalidJson("noncanonical revolving capital snapshot".into()));
        }
        Ok(state)
    }
}
