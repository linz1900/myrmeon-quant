//! Durable management protocol for the authority that owns one economic domain.
use crate::{Cash, Digest, EconError, InstrumentId, Json, LogicalOrderId, Result, StrategyId};
use crate::ids::AssetId;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
};

mod desk;
mod strategy_addition;
mod extension;
pub use extension::GrantExtension;
pub(crate) use extension::{ExtensionIntent, CONFIRMATION_SCHEMA};
pub use desk::{DeskPrincipal, RevolvingBook};
pub(crate) use desk::DESK;

pub(crate) fn cash(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

pub(crate) fn cash_json(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

fn disabled_limit() -> Json {
    Json::object().set("mode", Json::str("OFF"))
}

fn grant_limit<T>(row: &Json, key: &str, finite: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
    match field(row, key)? {
        value @ Json::Object(_) if value == &disabled_limit() => Ok(None),
        _ => finite().map(Some),
    }
}

pub(crate) fn principal_json(limit: Option<Cash>) -> Json {
    limit.map_or_else(disabled_limit, cash_json)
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
    fn parse_turnover(text: &str) -> Result<Cash> {
        // Cash alone accepts signs, whitespace and missing decimal components.
        let (whole, fraction) = text.split_once('.').map_or((text, None), |(w, f)| (w, Some(f)));
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(whole) || (whole.len() > 1 && whole.starts_with('0'))
            || fraction.is_some_and(|s| !digits(s) || s.len() > 8)
        {
            return Err(EconError::InvalidInput("invalid task turnover amount".into()));
        }
        Cash::parse(text)
    }

    fn from_json(row: &Json) -> Result<Self> {
        let value = Self {
            max_principal: cash(row, "max_principal")?,
            allow_additional_principal: row.bool_field("allow_additional_principal")?,
            max_cumulative_notional: row
                .config_str("max_cumulative_notional")?
                .map(Self::parse_turnover)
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
    /// None represents explicit OFF only. Account and Task limits still apply.
    pub principal_limit: Option<Cash>,
    /// None disables the Grant deadline only. Contracts retain their own deadlines.
    pub expires_at_ms: Option<u64>,
    pub task_limits: BTreeMap<String, CapitalTaskLimit>,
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
    pub fn has_disabled_limit(&self) -> bool {
        self.principal_limit.is_none() || self.expires_at_ms.is_none()
    }

    pub(crate) fn validate_limit_modes(&self) -> Result<()> {
        if self.has_disabled_limit()
            && (self.principal != "private-operator"
                || self.account_liability != CapitalAccountLiability::AllocatedCapital
                || !self.desk_source.as_ref().is_some_and(DeskPrincipal::allows_disabled_limits))
        {
            return Err(EconError::Unsupported("disabled limits require a controlled Spot desk"));
        }
        if self.principal_limit.is_some_and(|limit| !limit.is_positive())
            || self.expires_at_ms.is_some_and(|deadline| deadline == 0 || deadline > i64::MAX as u64)
        {
            return Err(EconError::InvalidInput("invalid finite Grant limit".into()));
        }
        Ok(())
    }

    pub fn contains_time(&self, now_ms: u64) -> bool {
        !self.revoked && self.expires_at_ms.is_none_or(|deadline| now_ms < deadline)
    }

    pub(crate) fn later_deadline(&self, next: &Self) -> bool {
        matches!((self.expires_at_ms, next.expires_at_ms), (Some(old), Some(new)) if new > old)
    }

    /// The owner reviews the new term and ceilings together. No implicit
    /// changes to the source, delegate, task membership or trading scope.
    pub fn validate_expired_renewal(&self, next: &Self) -> Result<()> {
        let mut original = self.clone();
        if let (Some(prior), Some(scope)) = (&self.desk_source, &next.desk_source) {
            if !self.revoked && self.later_deadline(next) && scope.includes_previous(prior) {
                original.desk_source.clone_from(&next.desk_source);
            }
        }
        original.validate_renewal(next)
    }

    pub fn validate_renewal(&self, next: &Self) -> Result<()> {
        let denied = || EconError::Conflict { what: "grant renewal changed identity or delegation" };
        self.validate_limit_modes()?;
        next.validate_limit_modes()?;
        if self.principal_limit.is_some() != next.principal_limit.is_some()
            || self.expires_at_ms.is_some() != next.expires_at_ms.is_some()
            || self.has_disabled_limit() && self.revoked
        {
            return Err(denied());
        }
        let mut expected = self.clone();
        expected.revoked = false; // Live revocations are terminal at admission.
        expected.grant.generation = self.generation.checked_add(1).ok_or_else(denied)?;
        expected.expires_at_ms = next.expires_at_ms;
        if self.desk_source.is_some() && self.account_liability == CapitalAccountLiability::AllocatedCapital {
            expected.principal_limit = next.principal_limit;
            for (id, task) in &mut expected.task_limits {
                task.max_principal = next.task_limits.get(id).ok_or_else(denied)?.max_principal;
            }
        }
        if &expected != next {
            return Err(denied());
        }
        Ok(())
    }

    /// Terms only. The owner must separately verify durable expiry, book
    /// ownership, the review digest and the current authorization clock.
    pub fn validate_task_addition<'a>(&self, next: &'a Self) -> Result<&'a StrategyId> {
        let denied = || EconError::Conflict { what: "invalid desk Task addition" };
        let (id, task) = next.task_limits.iter()
            .find(|(id, _)| !self.task_limits.contains_key(*id)).ok_or_else(denied)?;
        if self.revoked || !self.later_deadline(next)
            || self.account_liability != CapitalAccountLiability::AllocatedCapital
            || task.allow_additional_principal || self.principal_limit.is_some_and(|limit| task.max_principal > limit)
            || Self::read(&next.to_json())? != *next
        {
            return Err(denied());
        }
        let prior = self.desk_source.as_ref().ok_or_else(denied)?;
        let owner = next.desk_source.as_ref().and_then(|s| s.added_task_owner(prior, id))
            .ok_or_else(denied)?;
        let mut expected = self.clone();
        expected.grant.generation = self.generation.checked_add(1).ok_or_else(denied)?;
        expected.expires_at_ms = next.expires_at_ms;
        expected.desk_source.clone_from(&next.desk_source);
        expected.task_limits.insert(id.clone(), task.clone());
        if &expected != next {
            return Err(denied());
        }
        Ok(owner)
    }

    /// Bind this proposed Grant to a specific prior replacement projection.
    /// Computing a digest alone confers no authority.
    pub fn task_addition_digest(&self, prior_review: Digest) -> Digest {
        Digest::of_json(
            &Json::object()
                .set("schema", Json::str("myrmeon-desk-task-addition/1"))
                .set("prior_review_sha256", Json::str(prior_review.hex()))
                .set("next_grant_sha256", Json::str(Digest::of_json(&self.to_json()).hex())),
        )
    }

    pub fn read(row: &Json) -> Result<Self> {
        let grant = Self::read_terms(row)?;
        grant.validate_new_turnover_limits()?;
        Ok(grant)
    }

    // Committed grants retain their original limits across snapshots and Journal replay.
    fn read_terms(row: &Json) -> Result<Self> {
        if row.get("max_reinvest_bps").is_some() {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: obsolete grant terms"));
        }
        let task_limits = field(row, "task_limits")?
            .as_object()
            .ok_or_else(|| EconError::InvalidJson("invalid capital task limits".into()))?;
        let task_limits = task_limits
            .iter()
            .map(|(id, rule)| Ok((identifier(id)?, CapitalTaskLimit::from_json(rule)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let routes = row.config_array("instruments")?
            .ok_or(EconError::Unsupported("REINITIALIZE_REQUIRED: missing capital instrument scope"))?;
        let instruments = routes
            .iter()
            .map(|value| {
                InstrumentId::new(value.as_str().ok_or_else(|| {
                    EconError::InvalidJson("capital instrument must be a string".into())
                })?)
            })
            .collect::<Result<BTreeSet<_>>>()?;
        if routes.is_empty() || routes.len() != instruments.len() {
            return Err(EconError::InvalidInput(
                "capital instruments must be nonempty and unique".into(),
            ));
        }
        let grant = Self {
            grant: CapitalGrantRef::read(row)?,
            principal: identifier(row.str_field("principal")?)?,
            credential_binding: Digest::parse_hex(row.str_field("credential_binding")?)?,
            principal_limit: grant_limit(row, "principal_limit", || cash(row, "principal_limit"))?,
            expires_at_ms: grant_limit(row, "expires_at_ms", || row.uint_field("expires_at_ms"))?,
            desk_source: row.get("principal_source")
                .map(|scope| DeskPrincipal::read(scope, &task_limits)).transpose()?,
            task_limits,
            instruments,
            account_liability: match row.config_str("account_liability")? {
                None => CapitalAccountLiability::AllocatedCapital,
                Some("FULL_USD_M_WALLET") => CapitalAccountLiability::FullUsdMWallet,
                _ => return Err(EconError::InvalidInput("unknown capital account liability scope".into())),
            },
            revoked: false,
        };
        grant.validate_limit_modes()?;
        if grant.task_limits.is_empty()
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
            .set("principal_limit", principal_json(self.principal_limit))
            .set("expires_at_ms", self.expires_at_ms.map_or_else(disabled_limit, |ms| Json::int(ms as i64)))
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
        let mut grant = Self::read_terms(row)?;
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
    /// Optional permissions are part of the original, digest-bound definition.
    /// Neither a historical continuous contract nor a renamed version opts in.
    pub fn resume_if_running(&self) -> bool {
        self.kind == CapitalContractKind::Continuous
            && self.definition.str_field("restart_policy_v1") == Ok("RESUME_IF_RUNNING")
    }

    pub fn shared_quote(&self) -> bool {
        self.kind == CapitalContractKind::Continuous
            && self.definition.str_field("shared_quote_v1") == Ok("ACCOUNT_FREE")
    }

    /// A signed task for a desk-funded attribution book. Historical contracts
    /// with only shared_quote_v1 continue to require their original allocation.
    pub fn account_task(&self) -> Option<&str> {
        self.definition.get("account_task_v1").and_then(Json::as_str)
    }

    /// A live order is admitted as a native request, never a strategy decision.
    pub fn check_execution_scope(&self, mode: crate::ids::Mode) -> Result<()> {
        if self.strategy.as_str() == DESK
            || (self.kind == CapitalContractKind::SingleExecution && mode == crate::ids::Mode::Live)
            || self.definition.get("personal_ticket_floor_v1").is_some()
            || self.definition.get("personal_ticket_cap_v1").is_some()
            || self.definition.get("personal_market_v1").is_some()
            || (self.execution_id.is_some() && self.definition.get("personal_symbol_v1").is_some())
        {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: unsupported manual strategy contract"));
        }
        Ok(())
    }

    /// This per-order ceiling applies to both dedicated and account-funded books.
    pub fn desk_order_cap(&self) -> Result<Cash> {
        let invalid = || EconError::Unsupported("INVALID_DESK_CONTRACT_LIMITS");
        let terms = self.definition.get("desk_limits_v2").ok_or_else(invalid)?;
        let cap = Cash::parse(terms.str_field("max_order")?)?;
        if self.kind != CapitalContractKind::Continuous || self.execution_id.is_some()
            || self.strategy.as_str() == DESK || !cap.is_positive()
            || terms.as_object().is_none_or(|o| o.len() != 1)
            || self.definition.as_object().is_none_or(|fields| {
                !fields.contains_key("manifest") || !fields.contains_key("program")
                    || fields.keys().any(|key| !matches!(key.as_str(),
                        "instrument" | "manifest" | "program" | "manual_exit" | "position_transfer" | "desk_limits_v2"
                        | "restart_policy_v1" | "shared_quote_v1" | "account_task_v1" | "add_strategy_v1"))
            })
        {
            return Err(invalid());
        }
        Ok(cap)
    }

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
        if contract.definition.get("restart_policy_v1").is_some() && !contract.resume_if_running()
            || contract.definition.get("shared_quote_v1").is_some() && !contract.shared_quote()
        {
            return Err(EconError::Unsupported("INVALID_CONTINUOUS_CONTRACT_PERMISSION"));
        }
        if contract.definition.get("account_task_v1").is_some() {
            identifier(contract.definition.str_field("account_task_v1")?)?;
            if !contract.shared_quote() || contract.definition.get("desk_limits_v2").is_none() {
                return Err(EconError::Unsupported("INVALID_ACCOUNT_CASH_CONTRACT"));
            }
        }
        contract.check_strategy_addition()?;
        if contract.definition.get("desk_limits_v1").is_some() {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: obsolete cash contract"));
        }
        if contract.definition.get("desk_limits_v2").is_some() {
            contract.desk_order_cap()?;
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

/// One explicitly selected source book and the fixed-point quantity that
/// leaves its free inventory. Reservations, settlement and redemption keeps
/// stay with the source book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionTransferSource {
    pub source_strategy: StrategyId,
    pub quantity: Cash,
}

impl PositionTransferSource {
    fn read(row: &Json) -> Result<Self> {
        let source = Self {
            source_strategy: StrategyId::new(identifier(row.str_field("source_strategy")?)?)?,
            quantity: cash(row, "quantity")?,
        };
        reject_extra_fields(row, &source.to_json())?;
        Ok(source)
    }

    fn to_json(&self) -> Json {
        Json::object()
            .set("source_strategy", Json::str(self.source_strategy.as_str()))
            .set("quantity", cash_json(self.quantity))
    }
}

/// One immutable FIFO slice that moved between books. `delivered` is the
/// fragment's original delivered quantity, so its remaining entry fee keeps
/// the ordinary proportional amortization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionTransferLeg {
    pub fill_ref: Digest,
    pub at_ns: i64,
    pub quantity: Cash,
    pub cost: Cash,
    pub entry_fee: Cash,
}

impl PositionTransferLeg {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("fill_ref", Json::str(self.fill_ref.hex()))
            .set("at_ns", Json::int(self.at_ns))
            .set("quantity", cash_json(self.quantity))
            .set("cost", cash_json(self.cost))
            .set("entry_fee", cash_json(self.entry_fee))
    }

    pub fn from_json(row: &Json) -> Result<Self> {
        let leg = Self {
            fill_ref: Digest::parse_hex(row.str_field("fill_ref")?)?,
            at_ns: row.int_field("at_ns")?,
            quantity: cash(row, "quantity")?,
            cost: cash(row, "cost")?,
            entry_fee: cash(row, "entry_fee")?,
        };
        if !leg.quantity.is_positive() || leg.cost.is_negative() || leg.entry_fee.is_negative() {
            return Err(EconError::InvalidJson("invalid position transfer leg".into()));
        }
        reject_extra_fields(row, &leg.to_json())?;
        Ok(leg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionTransferSourceRecord {
    pub source_strategy: StrategyId,
    pub quantity: Cash,
    pub legs: Vec<PositionTransferLeg>,
}

impl PositionTransferSourceRecord {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("source_strategy", Json::str(self.source_strategy.as_str()))
            .set("quantity", cash_json(self.quantity))
            .set(
                "legs",
                Json::array(self.legs.iter().map(PositionTransferLeg::to_json).collect()),
            )
    }

    pub fn from_json(row: &Json) -> Result<Self> {
        let record = Self {
            source_strategy: StrategyId::new(identifier(row.str_field("source_strategy")?)?)?,
            quantity: cash(row, "quantity")?,
            legs: rows(row, "legs")?
                .iter()
                .map(PositionTransferLeg::from_json)
                .collect::<Result<_>>()?,
        };
        let total = record
            .legs
            .iter()
            .try_fold(Cash::ZERO, |sum, leg| sum.checked_add(leg.quantity))?;
        if !record.quantity.is_positive() || total != record.quantity {
            return Err(EconError::InvalidJson("position transfer source quantity mismatch".into()));
        }
        reject_extra_fields(row, &record.to_json())?;
        Ok(record)
    }
}

/// Durable, replayable proof of which lots moved between books. The original
/// buy fill identity stays intact; the destination fragment records the fee
/// share that travelled with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionTransferRecord {
    pub command_id: String,
    pub instrument: InstrumentId,
    pub asset: AssetId,
    pub task_id: String,
    pub destination_strategy: StrategyId,
    pub destination_allocation_id: String,
    pub sources: Vec<PositionTransferSourceRecord>,
}

impl PositionTransferRecord {
    /// The immutable receipt names the ordered sources and their quantities.
    /// Use one projection both when recording it and when restoring the legs.
    pub(crate) fn receipt_effect(&self) -> Result<Json> {
        let quantity = self.sources.iter().try_fold(Cash::ZERO, |sum, s| sum.checked_add(s.quantity))?;
        let sources = self.sources.iter().map(|source| {
            Json::object()
                .set("source_strategy", Json::str(source.source_strategy.as_str()))
                .set("quantity", cash_json(source.quantity))
        }).collect();
        Ok(Json::object()
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("asset", Json::str(self.asset.as_str()))
            .set("quantity", cash_json(quantity))
            .set("destination_strategy", Json::str(self.destination_strategy.as_str()))
            .set("destination_allocation_id", Json::str(&self.destination_allocation_id))
            .set("sources", Json::array(sources)))
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("command_id", Json::str(&self.command_id))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("asset", Json::str(self.asset.as_str()))
            .set("task_id", Json::str(&self.task_id))
            .set("destination_strategy", Json::str(self.destination_strategy.as_str()))
            .set(
                "destination_allocation_id",
                Json::str(&self.destination_allocation_id),
            )
            .set(
                "sources",
                Json::array(self.sources.iter().map(PositionTransferSourceRecord::to_json).collect()),
            )
    }

    pub fn from_json(row: &Json) -> Result<Self> {
        let record = Self {
            command_id: identifier(row.str_field("command_id")?)?,
            instrument: InstrumentId::new(identifier(row.str_field("instrument")?)?)?,
            asset: AssetId::new(identifier(row.str_field("asset")?)?)?,
            task_id: identifier(row.str_field("task_id")?)?,
            destination_strategy: StrategyId::new(identifier(row.str_field("destination_strategy")?)?)?,
            destination_allocation_id: identifier(row.str_field("destination_allocation_id")?)?,
            sources: rows(row, "sources")?
                .iter()
                .map(PositionTransferSourceRecord::from_json)
                .collect::<Result<_>>()?,
        };
        if record.sources.is_empty() {
            return Err(EconError::InvalidJson("empty position transfer".into()));
        }
        let mut seen = BTreeSet::new();
        if record
            .sources
            .iter()
            .any(|source| !seen.insert(source.source_strategy.clone()))
        {
            return Err(EconError::InvalidJson("duplicate position transfer source".into()));
        }
        reject_extra_fields(row, &record.to_json())?;
        Ok(record)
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
    /// Destination is fixed. The approval binds principal and surplus separately.
    ExitPrincipal {
        grant: CapitalGrantRef,
        allocation_id: String,
        amount: Cash,
        other_cash: Cash,
        financial_revision: u64,
        expires_at_ms: u64,
    },
    /// One operator-reviewed return of settled Spot inventory to the
    /// original desk. The destination is fixed and no grant is renewed.
    ExitPosition {
        grant: CapitalGrantRef,
        allocation_id: String,
        instrument: InstrumentId,
        asset: AssetId,
        quantity: Cash,
        financial_revision: u64,
        expires_at_ms: u64,
    },
    Split {
        grant: CapitalGrantRef,
        source_allocation_id: String,
        allocations: Vec<CapitalAllocationSpec>,
    },
    /// Move only explicitly selected free inventory between two books of this
    /// same account. No cash, principal, profit or spending capacity is made.
    TransferPosition {
        grant: CapitalGrantRef,
        task_id: String,
        allocation_id: String,
        strategy_id: StrategyId,
        instrument: InstrumentId,
        asset: AssetId,
        sources: Vec<PositionTransferSource>,
        financial_revision: u64,
    },
    ActivateContract {
        grant: CapitalGrantRef,
        contract: CapitalContract,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapitalCommand {
    pub command_id: String,
    pub action: CapitalAction,
    /// Desk replacement impact, or the distinct impact and terms digest
    /// required to add a Task. Stored with the command, outside the Grant.
    pub reviewed_replacement_digest: Option<Digest>,
}

impl CapitalCommand {
    /// Maximum remaining lifetime of a one-shot inactive-grant exit.
    pub const MAX_EXIT_REVIEW_MS: u64 = 60_000;

    /// Principal grants never authorize symbol registration or contract activation.
    pub fn is_desk_principal_action(&self) -> bool {
        match &self.action {
            CapitalAction::Authorize(grant) => grant.desk_source.is_some(),
            CapitalAction::Revoke(_) | CapitalAction::AddPrincipal { .. }
            | CapitalAction::ReturnPrincipal { .. } | CapitalAction::ExitPrincipal { .. } => true,
            CapitalAction::Allocate { allocation, .. } => allocation.pending_symbol.is_none(),
            CapitalAction::Split { allocations, .. } => (1..=2).contains(&allocations.len())
                && allocations.iter().all(|a| a.pending_symbol.is_none() && a.strategy.as_str() != DESK),
            CapitalAction::TransferPosition { .. } | CapitalAction::ExitPosition { .. } => true,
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
            | CapitalAction::ExitPosition { grant, .. }
            | CapitalAction::Split { grant, .. }
            | CapitalAction::TransferPosition { grant, .. }
            | CapitalAction::ActivateContract { grant, .. } => grant,
        }
    }

    pub fn is_operator_command(&self) -> bool {
        matches!(
            self.action,
            CapitalAction::Authorize(_) | CapitalAction::Revoke(_) | CapitalAction::ExitPrincipal { .. }
                | CapitalAction::ExitPosition { .. }
        )
    }

    pub fn from_json(row: &Json) -> Result<Self> {
        Self::decode(row, CapitalGrant::read)
    }

    pub(crate) fn from_journal_json(row: &Json) -> Result<Self> {
        if row.get("reviewed_replacement_digest").is_some() {
            return Err(EconError::InvalidInput(
                "legacy capital event cannot carry a replacement review".into(),
            ));
        }
        let command = Self::decode(row, CapitalGrant::read_terms)?;
        if matches!(&command.action, CapitalAction::Authorize(g) if g.has_disabled_limit()) {
            return Err(EconError::Unsupported("legacy authorization requires finite limits"));
        }
        Ok(command)
    }

    fn decode(row: &Json, read_grant: fn(&Json) -> Result<CapitalGrant>) -> Result<Self> {
        let grant = CapitalGrantRef::read(row)?;
        let action = match row.str_field("action")? {
            "AUTHORIZE" => CapitalAction::Authorize(read_grant(row)?),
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
                other_cash: row.config_str("other_cash")?.map(Cash::parse).transpose()?.unwrap_or(Cash::ZERO),
                financial_revision: row.uint_field("financial_revision")?,
                expires_at_ms: row.uint_field("expires_at_ms")?,
            },
            "EXIT_POSITION" => CapitalAction::ExitPosition {
                grant,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                instrument: InstrumentId::new(identifier(row.str_field("instrument")?)?)?,
                asset: AssetId::new(identifier(row.str_field("asset")?)?)?,
                quantity: cash(row, "quantity")?,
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
            "TRANSFER_POSITION" => CapitalAction::TransferPosition {
                grant,
                task_id: identifier(row.str_field("task_id")?)?,
                allocation_id: identifier(row.str_field("allocation_id")?)?,
                strategy_id: StrategyId::new(identifier(row.str_field("strategy_id")?)?)?,
                instrument: InstrumentId::new(identifier(row.str_field("instrument")?)?)?,
                asset: AssetId::new(identifier(row.str_field("asset")?)?)?,
                sources: rows(row, "sources")?
                    .iter()
                    .map(PositionTransferSource::read)
                    .collect::<Result<_>>()?,
                financial_revision: row.uint_field("financial_revision")?,
            },
            "ACTIVATE_CONTRACT" => CapitalAction::ActivateContract {
                grant,
                contract: CapitalContract::from_json(field(row, "contract")?)?,
            },
            _ => return Err(EconError::InvalidInput("unknown capital action".into())),
        };
        let reviewed_replacement_digest = match row.get("reviewed_replacement_digest") {
            None => None,
            Some(Json::Str(hex)) if matches!(&action, CapitalAction::Authorize(g)
                if g.generation > 1 && g.desk_source.is_some())
                && hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                Some(Digest::parse_hex(hex)?)
            }
            Some(_) => return Err(EconError::InvalidInput("invalid desk replacement review".into())),
        };
        let command = Self {
            command_id: identifier(row.str_field("command_id")?)?,
            action,
            reviewed_replacement_digest,
        };
        reject_extra_fields(row, &command.to_json())?;
        Ok(command)
    }

    pub fn to_json(&self) -> Json {
        let row = self
            .grant_ref()
            .write(Json::object())
            .set("command_id", Json::str(&self.command_id));
        let row = match self.reviewed_replacement_digest {
            Some(digest) => row.set("reviewed_replacement_digest", Json::str(digest.hex())),
            None => row,
        };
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
                allocation_id, amount, other_cash, financial_revision, expires_at_ms, ..
            } => row
                .set("action", Json::str("EXIT_PRINCIPAL"))
                .set("allocation_id", Json::str(allocation_id))
                .set("amount", cash_json(*amount))
                .set("other_cash", cash_json(*other_cash))
                .set("financial_revision", Json::int(*financial_revision as i64))
                .set("expires_at_ms", Json::int(*expires_at_ms as i64)),
            CapitalAction::ExitPosition {
                allocation_id, instrument, asset, quantity, financial_revision, expires_at_ms, ..
            } => row
                .set("action", Json::str("EXIT_POSITION"))
                .set("allocation_id", Json::str(allocation_id))
                .set("instrument", Json::str(instrument.as_str()))
                .set("asset", Json::str(asset.as_str()))
                .set("quantity", cash_json(*quantity))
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
            CapitalAction::TransferPosition {
                task_id,
                allocation_id,
                strategy_id,
                instrument,
                asset,
                sources,
                financial_revision,
                ..
            } => row
                .set("action", Json::str("TRANSFER_POSITION"))
                .set("task_id", Json::str(task_id))
                .set("allocation_id", Json::str(allocation_id))
                .set("strategy_id", Json::str(strategy_id.as_str()))
                .set("instrument", Json::str(instrument.as_str()))
                .set("asset", Json::str(asset.as_str()))
                .set(
                    "sources",
                    Json::array(
                        sources
                            .iter()
                            .map(PositionTransferSource::to_json)
                            .collect(),
                    ),
                )
                .set("financial_revision", Json::int(*financial_revision as i64)),
            CapitalAction::ActivateContract { contract, .. } => row
                .set("action", Json::str("ACTIVATE_CONTRACT"))
                .set("contract", contract.to_json()),
        }
    }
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
    pub principal_sources: CapitalPrincipalSources,
    pub revolving: Option<RevolvingBook>,
    pub bound_instrument: Option<InstrumentId>,
    pub(crate) unattributed_cost_cut: u64,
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

impl CapitalAllocation {
    pub fn to_json(&self) -> Json {
        let mut row = Json::object()
            .set("allocation_id", Json::str(&self.allocation_id))
            .set("task_id", Json::str(&self.task_id))
            .set("strategy_id", Json::str(self.strategy.as_str()))
            .set("principal", cash_json(self.principal))
            .set(
                "allow_additional_principal",
                Json::Bool(self.allow_additional_principal),
            )
            .set("principal_sources", self.principal_sources.to_json())
            .set("unattributed_cost_cut", Json::int(self.unattributed_cost_cut as i64));
        if let Some(book) = &self.revolving {
            row = row.set("revolving", book.to_json());
        }
        if let Some(instrument) = &self.bound_instrument {
            row = row.set("instrument", Json::str(instrument.as_str()));
        }
        row
    }

    fn from_json(row: &Json) -> Result<Self> {
        Ok(Self {
            allocation_id: identifier(row.str_field("allocation_id")?)?,
            task_id: identifier(row.str_field("task_id")?)?,
            strategy: StrategyId::new(identifier(row.str_field("strategy_id")?)?)?,
            principal: cash(row, "principal")?,
            allow_additional_principal: row.bool_field("allow_additional_principal")?,
            revolving: row.get("revolving").map(RevolvingBook::read).transpose()?,
            principal_sources: CapitalPrincipalSources::from_json(row.get("principal_sources")
                .ok_or(EconError::Unsupported("REINITIALIZE_REQUIRED: missing capital provenance"))?)?,
            bound_instrument: row
                .config_str("instrument")?
                .map(InstrumentId::new)
                .transpose()?,
            unattributed_cost_cut: row
                .config_integer_in("unattributed_cost_cut", 0, i64::MAX)?
                .ok_or(EconError::Unsupported("REINITIALIZE_REQUIRED: missing allocation fee evidence"))? as u64,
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
    #[cfg(feature = "client-range-fixtures")]
    pub fn from_canonical_owner(row: &Json) -> Result<Self> {
        let owner = Self::from_json(row)?;
        if owner.generation == 0 || owner.to_json() != *row {
            return Err(EconError::InvalidJson("invalid observation owner".into()));
        }
        Ok(owner)
    }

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
    pub prior_membership: Option<Box<CapitalGrant>>,
    pub affected_strategies: BTreeSet<StrategyId>,
    pub all_managed: bool,
    pub credits: BTreeMap<StrategyId, Cash>,
    pub returned: Option<(String, Cash)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PositionTransferFlows {
    pub cost_in: Cash,
    pub cost_out: Cash,
    pub fee_in: Cash,
    pub fee_out: Cash,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapitalState {
    pub(crate) grant: Option<CapitalGrant>,
    // Bind the current switched terms to their exact original command and receipt.
    pub(crate) switched_authorization: Option<Box<CapitalCommand>>,
    // Exact first activations remain available after a contract is superseded.
    pub(crate) strategy_additions: Vec<CapitalCommand>,
    pub(crate) expired_grant_generation: u64,
    // Fixed books have no revolving generation counter. Entries apply
    // only to the current contract and are removed on replacement.
    pub(crate) expired_fixed: BTreeSet<StrategyId>,
    pub(crate) committed_principal: Cash,
    pub(crate) task_committed: BTreeMap<String, Cash>,
    pub(crate) allocations: BTreeMap<String, CapitalAllocation>,
    pub(crate) books: BTreeMap<StrategyId, String>,
    pub(crate) contracts: BTreeMap<StrategyId, (CapitalGrantRef, CapitalContract)>,
    pub(crate) contract_books: BTreeMap<String, StrategyId>,
    // Derived from the original activation receipts, never from a strategy tag.
    pub(crate) activations: BTreeMap<StrategyId, BTreeMap<u64, String>>,
    // Exact scoped ends survive replacement. Never infer them from expiry,
    // grant revocation, a tag or the absence of a Worker.
    pub(crate) contract_ends: BTreeMap<Digest, (u64, CapitalCommand)>,
    // Journal sequence -> (authority time, original reviewed installation).
    // An expiry can precede the last matching observation of a running drain.
    pub(crate) desk_expiries: BTreeMap<u64, (u64, CapitalCommand)>,
    pub(crate) executions: BTreeMap<String, Option<String>>,
    pub(crate) order_owners: BTreeMap<LogicalOrderId, CapitalOrderOwnership>,
    pub(crate) receipts: BTreeMap<String, CapitalReceipt>,
    pub(crate) extension_intent: Option<Box<ExtensionIntent>>,
    pub(crate) pending: Option<PendingCapital>,
    pub(crate) position_transfers: Vec<PositionTransferRecord>,
    pub(crate) transfer_flows: BTreeMap<StrategyId, PositionTransferFlows>,
    pub(crate) transferred_fills: BTreeMap<StrategyId, BTreeSet<Digest>>,
}

impl CapitalState {
    // A grant transition is itself the durable proof of closure. No
    // additional event or per-order scan is required on the trading path.
    pub(crate) fn retire_grant_contracts(&mut self) {
        let Some(grant) = self.grant.as_ref() else { return };
        for (bound, contract) in self.contracts.values() {
            if bound == &grant.grant {
                if let Some(book) = self.allocations.get_mut(&contract.allocation_id)
                    .and_then(|a| a.revolving.as_mut())
                {
                    book.closed_contract_generation = book.closed_contract_generation.max(contract.generation);
                }
            }
        }
    }

    pub fn grant_expired(&self) -> bool {
        self.grant().is_some_and(|g| g.generation <= self.expired_grant_generation)
    }

    /// Assets, including retained earnings, never override the separate risk ceilings.
    pub fn trading_limit(&self, book: &CapitalAllocation) -> Result<Cash> {
        book.managed_principal()?.checked_add(book.surplus()?)
    }

    pub fn grant(&self) -> Option<&CapitalGrant> {
        self.grant.as_ref()
    }

    /// Renewal and revocation fence every task. An atomic first activation
    /// preserves the original membership for existing workers until ACK.
    pub fn confirmed_grant(&self) -> Option<&CapitalGrant> {
        if self.pending.as_ref().is_some_and(|pending| pending.all_managed) {
            return None;
        }
        self.pending.as_ref().and_then(|p| p.prior_membership.as_deref())
            .or_else(|| self.grant()).filter(|grant| !grant.revoked && !self.grant_expired())
    }

    pub fn allocated_principal(&self) -> Cash {
        self.committed_principal
    }

    /// Grant headroom only. None is explicit OFF, never an available cash amount.
    pub fn remaining_principal(&self) -> Option<Cash> {
        let Some(grant) = self.grant() else { return Some(Cash::ZERO) };
        grant.principal_limit.map(|limit| self.remaining_after_commitments(limit))
    }

    pub fn remaining_principal_json(&self) -> Json {
        principal_json(self.remaining_principal())
    }

    pub(crate) fn remaining_after_commitments(&self, cap: Cash) -> Cash {
        Cash::from_raw(cap.raw()
            .saturating_sub(self.committed_principal.raw())
            .saturating_sub(self.pending_return(None).raw())
            .max(0))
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

    pub fn ended_contract(&self, command: &Digest) -> Option<(u64, &CapitalContract)> {
        let (sequence, activation) = self.contract_ends.get(command)?;
        let CapitalAction::ActivateContract { contract, .. } = &activation.action else { return None; };
        Some((*sequence, contract))
    }

    pub fn expired_desk_contracts(&self) -> impl Iterator<Item = (u64, &CapitalContract)> {
        self.desk_expiries.iter().filter_map(|(&seq, (_, activation))| {
            let CapitalAction::ActivateContract { contract, .. } = &activation.action else { return None; };
            Some((seq, contract))
        })
    }

    fn verified_contract_end(&self, sequence: u64, activation: &CapitalCommand) -> Option<()> {
        let CapitalAction::ActivateContract { contract, .. } = &activation.action else { return None; };
        let owner = &contract.strategy;
        let book = self.allocation_for_strategy(owner)?;
        let current = self.contract(owner)?;
        let (start, command) = self.activations.get(owner)?.range(..sequence).next_back()?;
        let receipt = self.receipt(command)?;
        (*start > 0 && command == &activation.command_id
            && receipt.command_digest == Digest::of_json(&activation.to_json())
            && receipt.effect.str_field("contract_id").ok()? == contract.contract_id
            && receipt.effect.uint_field::<u64>("contract_generation").ok()? == contract.generation
            && contract.allocation_id == book.allocation_id
            && self.contract_books.get(&contract.contract_id)? == owner
            && contract.generation <= book.revolving.as_ref()?.closed_contract_generation
            && (contract.generation < current.generation || contract == current)).then_some(())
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

    /// Preflight for the Service and the Core writer. This checks the stable
    /// task/book binding only. Activation also checks the grant clock, prior
    /// generation, actual ledger, account evidence and the instrument.
    pub fn desk_contract_book_ready(&self, contract: &CapitalContract) -> bool {
        let Some(grant) = self.confirmed_grant() else { return false };
        let Some(scope) = grant.desk_source.as_ref() else { return false };
        let owner = &contract.strategy;
        let task = contract.account_task();
        match self.allocation(&contract.allocation_id) {
            Some(a) => a.strategy == *owner && !contract.adds_strategy()
                && scope.allows(&a.task_id, owner)
                && a.revolving.as_ref().is_some_and(|r| r.deficit.is_zero()
                    && r.account_free == task.is_some())
                && task.is_none_or(|id| id == a.task_id && contract.shared_quote()
                    && self.contract(owner).is_some_and(|old| old.account_task() == Some(id)
                        && old.allocation_id == a.allocation_id
                        && old.generation.checked_add(1) == Some(contract.generation))),
            None => contract.generation == 1 && contract.shared_quote()
                && task.is_some_and(|id| if contract.adds_strategy() {
                    grant.with_added_strategy(contract).is_ok()
                } else {
                    scope.allows(id, owner)
                })
                && self.contract(owner).is_none() && self.allocation_for_strategy(owner).is_none(),
        }
    }

    /// Only an explicitly transferred, never funded book on a never funded
    /// Task can receive its initial draw via ADD_PRINCIPAL. Its permanent
    /// additional-principal permission remains unchanged.
    pub(crate) fn first_inventory_funding(&self, a: &CapitalAllocation) -> bool {
        !self.task_committed.contains_key(&a.task_id)
            && self.transferred_fills.contains_key(&a.strategy)
            && a.principal.is_zero()
            && a.principal_sources == CapitalPrincipalSources::default()
            && a.revolving.as_ref().is_some_and(|r| !r.account_free && r.returned.is_zero())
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

    pub fn position_transfers(&self) -> impl Iterator<Item = &PositionTransferRecord> {
        self.position_transfers.iter()
    }

    pub fn position_transfer_flows(&self, strategy: &StrategyId) -> Result<PositionTransferFlows> {
        Ok(self.transfer_flows.get(strategy).copied().unwrap_or_default())
    }

    pub(crate) fn transferred_basis(&self, record: &PositionTransferRecord)
        -> Result<BTreeMap<StrategyId, PositionTransferFlows>>
    {
        let mut changes = BTreeMap::new();
        let mut to = self.position_transfer_flows(&record.destination_strategy)?;
        for source in &record.sources {
            let mut from = self.position_transfer_flows(&source.source_strategy)?;
            for leg in &source.legs {
                from.cost_out = from.cost_out.checked_add(leg.cost)?;
                from.fee_out = from.fee_out.checked_add(leg.entry_fee)?;
                to.cost_in = to.cost_in.checked_add(leg.cost)?;
                to.fee_in = to.fee_in.checked_add(leg.entry_fee)?;
            }
            changes.insert(source.source_strategy.clone(), from);
        }
        changes.insert(record.destination_strategy.clone(), to);
        Ok(changes)
    }

    pub(crate) fn record_transfer(&mut self, record: PositionTransferRecord,
        changes: BTreeMap<StrategyId, PositionTransferFlows>) {
        let fills = self.transferred_fills.entry(record.destination_strategy.clone()).or_default();
        for source in &record.sources {
            fills.extend(source.legs.iter().map(|leg| leg.fill_ref));
        }
        self.transfer_flows.extend(changes);
        self.position_transfers.push(record);
    }

    // One pending command at a time. A revoked Spot exit is the only
    // transfer to the desk and has exactly one source. Its original record
    // also identifies the inventory held until the matching Journal ACK.
    pub(crate) fn pending_position_credit(&self) -> Option<(&StrategyId, &AssetId, Cash)> {
        let pending = self.pending.as_ref()?;
        let record = self.position_transfers.last()?;
        if record.command_id != pending.command_id || record.destination_strategy.as_str() != DESK {
            return None;
        }
        let [source] = record.sources.as_slice() else { return None };
        Some((&record.destination_strategy, &record.asset, source.quantity))
    }

    pub fn pending_receipt(&self) -> Option<&CapitalReceipt> {
        self.receipt(&self.pending.as_ref()?.command_id)
    }

    pub fn cancellation_grant(&self, strategy: &StrategyId) -> Option<&CapitalGrantRef> {
        if self.pending.as_ref().is_some_and(|pending| {
            pending.all_managed || pending.affected_strategies.contains(strategy)
        }) {
            return None;
        }
        let (bound, _) = self.contracts.get(strategy)?;
        let current = &self.grant.as_ref()?.grant;
        (current.grant_id == bound.grant_id && current.generation >= bound.generation)
            .then_some(bound)
    }

    /// Match the original managed placement against today's independently
    /// confirmed cancellation authority. This grants no placement lease.
    pub fn cancellation_owner(
        &self, id: &LogicalOrderId, instrument: &InstrumentId, approval: u64, durable: u64,
    ) -> Option<&CapitalOrderOwnership> {
        let bound = self.order_owner(id)?;
        let owner = &bound.strategy;
        let current = self.contract(owner)?;
        let current_grant = self.cancellation_grant(owner)?;
        let allocation = self.allocation_for_strategy(owner)?;
        let grant = self.grant()?;
        if approval == 0 || approval > durable || bound.generation == 0
            || self.contract_books.get(&bound.contract_id) != Some(owner)
            || current.strategy != *owner || allocation.strategy != *owner
            || allocation.allocation_id != bound.allocation_id || current.allocation_id != bound.allocation_id
            || allocation.bound_instrument.as_ref() != Some(instrument)
            || current.definition.str_field("instrument").ok()? != instrument.as_str()
            || bound.grant.grant_id != current_grant.grant_id || bound.grant.generation == 0
            || bound.grant.generation > current_grant.generation
            || grant.desk_source.as_ref().is_some_and(|source| {
                allocation.revolving.is_none() || !source.allows(&allocation.task_id, owner)
                    || !grant.instruments.contains(instrument)
            })
        {
            return None;
        }
        if bound.contract_id == current.contract_id {
            return (bound.generation == current.generation && bound.execution_id == current.execution_id
                && bound.grant == *current_grant).then_some(bound);
        }
        if bound.generation >= current.generation
            || bound.execution_id.is_some() != current.execution_id.is_some()
            || bound.execution_id.as_ref().is_some_and(|id| current.execution_id.as_ref() == Some(id))
            || bound.execution_id.is_none() && grant.desk_source.is_none()
        {
            return None;
        }

        // Only one explicitly selected superseded order reaches this cold
        // lookup. A contract ID alone can be reused on the same book.
        // Prove that its activation was the one in force at approval.
        let history = self.activations.get(owner)?;
        if history.len() as u64 != current.generation { return None; }
        let mut executions = BTreeSet::new();
        for (index, (start, command)) in history.iter().enumerate() {
            let receipt = self.receipt(command)?;
            let effect = &receipt.effect;
            let name = effect.str_field("contract_id").ok()?;
            let generation = effect.uint_field::<u64>("contract_generation").ok()?;
            if self.contract_books.get(name) != Some(owner) || *start != receipt.sequence
                || generation != index as u64 + 1
            { return None; }
            let [book] = rows(effect, "affected_allocations").ok()? else { return None; };
            if receipt.sequence == 0 || receipt.sequence > durable
                || book.str_field("allocation_id").ok()? != bound.allocation_id
                || book.str_field("strategy_id").ok()? != owner.as_str()
                || book.str_field("task_id").ok()? != allocation.task_id
                || book.str_field("instrument").ok()? != instrument.as_str()
                || generation > current.generation
            {
                return None;
            }
            let execution = match effect.get("execution_id")? {
                Json::Null => None,
                value => Some(value.as_str()?),
            };
            // Earlier uses of this public name have already ended. Only
            // the generation spanning the exact approval owns the order.
            // Execution IDs, unlike public names, are single-use.
            if execution.is_some_and(|id| !executions.insert(id))
                || generation == bound.generation && (name != bound.contract_id
                    || execution != bound.execution_id.as_deref())
                || generation == current.generation && (name != current.contract_id
                    || execution != current.execution_id.as_deref())
            { return None; }
            if generation > bound.generation {
                if receipt.sequence <= approval || name == bound.contract_id
                    || execution.is_some() != bound.execution_id.is_some()
                { return None; }
            } else if receipt.sequence >= approval {
                return None;
            }
        }
        Some(bound)
    }

    pub fn confirmed_contract(&self, strategy: &StrategyId) -> Option<&CapitalContract> {
        let contract = self.contract(strategy)?;
        let grant = self.grant.as_ref()?;
        let allocation = self.allocation(&contract.allocation_id)?;
        if self.cancellation_grant(strategy)? != &grant.grant
            || grant.revoked || self.grant_expired()
            || self.expired_fixed.contains(strategy)
            || allocation.revolving.as_ref().is_some_and(|r| r.closed_contract_generation >= contract.generation)
        {
            return None;
        }
        Some(contract)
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
            .set("grant_expired", Json::Bool(self.grant_expired()))
            .set("allocated_principal", cash_json(self.committed_principal))
            .set("remaining_principal", self.remaining_principal_json())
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
        let row = self
            .to_json()
            .set("schema", Json::str("myrmeon-capital-state/4"))
            .set("expired_grant_generation", Json::int(self.expired_grant_generation as i64))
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
            );
        let row = match &self.extension_intent {
            Some(intent) => row
                .set("schema", Json::str("myrmeon-capital-state/5"))
                .set("extension_intent", intent.to_json()),
            None => row,
        };
        let row = match &self.switched_authorization {
            Some(command) => row
                .set("schema", Json::str("myrmeon-capital-state/6"))
                .set("switched_authorization", command.to_json()),
            None => row,
        };
        let row = if self.strategy_additions.is_empty() { row } else {
            row.set("schema", Json::str("myrmeon-capital-state/7"))
                .set("strategy_additions", Json::array(self.strategy_additions.iter()
                    .map(CapitalCommand::to_json).collect()))
        };
        let row = if self.contract_ends.is_empty() { row } else {
            row.set("schema", Json::str("myrmeon-capital-state/8"))
                .set("contract_ends", Json::array(self.contract_ends.iter()
                    .map(|(stop, (seq, activation))| Json::object()
                        .set("stop", Json::str(stop.hex()))
                        .set("sequence", Json::int(*seq as i64))
                        .set("activation", activation.to_json())).collect()))
        };
        let row = if self.desk_expiries.is_empty() { row } else {
            row.set("schema", Json::str("myrmeon-capital-state/8"))
                .set("desk_expiries", Json::array(self.desk_expiries.iter()
                    .map(|(seq, (now, activation))| Json::object()
                        .set("sequence", Json::int(*seq as i64))
                        .set("authority_time_ms", Json::int(*now as i64))
                        .set("activation", activation.to_json())).collect()))
        };
        let row = if self.expired_fixed.is_empty() { row } else {
            row.set("expired_fixed_contracts", Json::array(self.expired_fixed.iter()
                .map(|id| Json::str(&self.contract(id).expect("expired fixed contract").contract_id)).collect()))
        };
        if self.position_transfers.is_empty() {
            row
        } else {
            row.set(
                "position_transfers",
                Json::array(
                    self.position_transfers
                        .iter()
                        .map(PositionTransferRecord::to_json)
                        .collect(),
                ),
            )
        }
    }

    fn check_switched_authorization(&self) -> Result<()> {
        let invalid = || EconError::Conflict { what: "unverified switched Grant authorization" };
        let Some(current) = self.grant().filter(|grant| grant.has_disabled_limit()) else {
            return if self.switched_authorization.is_none() { Ok(()) } else { Err(invalid()) };
        };
        let command = self.switched_authorization.as_ref().ok_or_else(invalid)?;
        let CapitalAction::Authorize(authorized) = &command.action else { return Err(invalid()) };
        let receipt = self.receipt(&command.command_id).ok_or_else(invalid)?;
        let mut expected = authorized.clone();
        // This generation starts at its own authorization, so only subsequent
        // receipts can prove revocation or a later extension. Never let a lost
        // intent fall back to the immediate ACK used by pre-switch formats.
        let mut last_extension = None;
        for later in self.receipts.values().filter(|r| r.sequence > receipt.sequence) {
            if later.effect.get("grant_extension").is_some() {
                last_extension = Some(later.sequence.max(last_extension.unwrap_or_default()));
            } else if later.effect.get("affected_allocations").and_then(Json::as_array).is_some_and(Vec::is_empty) {
                let revoke = CapitalCommand {
                    command_id: later.command_id.clone(),
                    action: CapitalAction::Revoke(authorized.grant.clone()),
                    reviewed_replacement_digest: None,
                };
                expected.revoked |= later.command_digest == Digest::of_json(&revoke.to_json());
            }
        }
        // Revocation clears the latest intent. Otherwise the owner verifies its
        // exact previous term, confirmation and installed deadline separately.
        if authorized.later_deadline(current) && last_extension.is_some() {
            expected.expires_at_ms = current.expires_at_ms;
        }
        let mut reviewed = current.clone();
        self.undo_later_additions(&mut reviewed, receipt.sequence)?;
        if expected != reviewed || receipt.command_digest != Digest::of_json(&command.to_json())
            || self.pending.as_ref().is_some_and(|p| p.command_id == command.command_id && !p.all_managed)
            || self.extension_intent.as_ref().map(|i| i.event.sequence) != last_extension.filter(|_| !expected.revoked)
            || current.expires_at_ms.is_none()
                && (self.expired_grant_generation != 0 || last_extension.is_some())
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn from_state_json(value: &Json) -> Result<Self> {
        if !matches!(value.str_field("schema")?, "myrmeon-capital-state/4" | "myrmeon-capital-state/5" | "myrmeon-capital-state/6" | "myrmeon-capital-state/7" | "myrmeon-capital-state/8") {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible capital state schema; verify exchange state and reset the profile"));
        }
        let mut state = Self {
            grant: match field(value, "grant")? {
                Json::Null => None,
                row => Some(CapitalGrant::from_state_json(row)?),
            },
            switched_authorization: value.get("switched_authorization")
                .map(CapitalCommand::from_json).transpose()?.map(Box::new),
            expired_grant_generation: value.uint_field("expired_grant_generation")?,
            extension_intent: value.get("extension_intent").map(ExtensionIntent::read).transpose()?,
            committed_principal: cash(value, "allocated_principal")?,
            ..Self::default()
        };
        if state.expired_grant_generation > state.grant().map_or(0, |g| g.generation) {
            return Err(EconError::InvalidJson("invalid expired grant generation".into()));
        }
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
            receipt.grant_extension()?;
            if let Some(id) = receipt.effect.get("contract_id") {
                let owner = state.contract_books.get(id.as_str().unwrap_or_default())
                    .ok_or(EconError::Conflict { what: "missing activation book" })?;
                if state.activations.entry(owner.clone()).or_default()
                    .insert(receipt.sequence, receipt.command_id.clone()).is_some()
                {
                    return Err(EconError::Conflict { what: "duplicate activation sequence" });
                }
            }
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
        if let Some(list) = value.get("position_transfers") {
            let list = list.as_array().ok_or_else(|| {
                EconError::InvalidJson("invalid position transfer history".into())
            })?;
            let mut commands = BTreeSet::new();
            for row in list {
                let record = PositionTransferRecord::from_json(row)?;
                if !commands.insert(record.command_id.clone()) {
                    return Err(EconError::Conflict {
                        what: "duplicate position transfer record",
                    });
                }
                let changes = state.transferred_basis(&record)?;
                state.record_transfer(record, changes);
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
            if state.grant().is_some_and(|g| g.desk_source.is_some()) {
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
                prior_membership: None,
                credits,
                returned,
                affected_strategies,
                all_managed: row.bool_field("all_managed")?,
            });
        }
        if value.get("expired_fixed_contracts").is_some() {
            for row in rows(value, "expired_fixed_contracts")? {
                let id = row.as_str().ok_or(EconError::InvalidJson("fixed contract id".into()))?;
                let owner = state.contract_books.get(id).ok_or(EconError::NotFound {what:"closed fixed book"})?;
                if state.contract(owner).is_none_or(|c| c.contract_id != id)
                    || state.allocation_for_strategy(owner).is_none_or(|a| a.revolving.is_some())
                    || !state.expired_fixed.insert(owner.clone())
                {
                    return Err(EconError::Conflict {what:"invalid fixed contract expiry"});
                }
            }
        }
        if value.get("strategy_additions").is_some() {
            state.strategy_additions = rows(value, "strategy_additions")?.iter()
                .map(CapitalCommand::from_json).collect::<Result<_>>()?;
        }
        let mut seen = BTreeSet::new();
        let mut sequences = BTreeSet::new();
        if value.get("contract_ends").is_some() {
            for row in rows(value, "contract_ends")? {
                let stop = Digest::parse_hex(row.str_field("stop")?)?;
                let sequence = row.uint_field::<u64>("sequence")?;
                let activation = CapitalCommand::from_journal_json(field(row, "activation")?)?;
                if state.verified_contract_end(sequence, &activation).is_none()
                    || !seen.insert(activation.command_id.clone())
                    || !sequences.insert(sequence)
                    || state.contract_ends.insert(stop, (sequence, activation)).is_some()
                {
                    return Err(EconError::Conflict { what: "unverified scoped contract end" });
                }
            }
        }
        if value.get("desk_expiries").is_some() {
            for row in rows(value, "desk_expiries")? {
                let sequence = row.uint_field::<u64>("sequence")?;
                let now = row.uint_field::<u64>("authority_time_ms")?;
                let activation = CapitalCommand::from_journal_json(field(row, "activation")?)?;
                if !matches!(&activation.action, CapitalAction::ActivateContract { contract, .. }
                    if contract.expires_at_ms <= now)
                    || state.verified_contract_end(sequence, &activation).is_none()
                    || !seen.insert(activation.command_id.clone()) || !sequences.insert(sequence)
                {
                    return Err(EconError::Conflict { what: "unverified desk contract expiry" });
                }
                state.desk_expiries.insert(sequence, (now, activation));
            }
        }
        state.restore_strategy_additions()?;
        state.check_switched_authorization()?;
        if state.to_state_json() != *value {
            return Err(EconError::InvalidJson("noncanonical capital snapshot".into()));
        }
        Ok(state)
    }
}
