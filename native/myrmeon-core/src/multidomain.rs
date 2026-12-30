//! Real multi-risk-domain execution lanes and optional cross-domain behavior ownership.
//!
//! One trusted Trading Service hosts several *independent* economic lanes. Each lane is one
//! `EconomicCore` owner with its own `DomainLedger`, domain event sequence and Journal
//! stream (`domain:{risk_domain}`). There is no global economic queue, no shared sequence
//! and no second service process.
//!
//! ## Real-account authority (never faked with API keys/aliases)
//! The routing key is the *real* `venue + authenticated account + product + mode`. Installing
//! two lanes with the same key is refused: one real account/ledger can only have one
//! authoritative `DomainLedger`. Different real accounts and independent perpetual margin
//! domains get independent lanes; a spot account and its perp margin domain also stay
//! independent. Using a different `risk_domain` id, `client_namespace` or API-key alias
//! cannot create a second ledger for the same real account.
//!
//! ## Cross-domain behavior (directive D05)
//! * No configured Parent rule: `admit` goes straight to the owning core. The shared owner
//!   is never called, takes no lock and exchanges no message (`zero_coordination` counters).
//! * Parent rules exist: one *single serial shared owner* (`SharedBehaviorOwner`) adjudicates
//!   the shared groups before the domain turn installs anything, while every lane keeps its
//!   own ledger, sequence and capital authorization. There are no distributed transactions:
//!   a decision never installs responsibility in two ledgers, and a decision whose actions
//!   span several real domains is rejected explicitly.
//! * A rule that spans a risk domain not hosted by this Trading Service is rejected as
//!   `unsupported: cross-service coordination` (no distributed two-phase commit, no solver).
//!
//! Engineering contention is never a business rejection: this module returns business codes
//! only (see `coordination::{classify_rejection_code, is_business_rejection_code}`), and
//! measures/reports serial-owner wait and turn duration instead of surfacing LOCK_BUSY.

use crate::coordination::{
    classify_rejection_code, BehaviorIntent, BehaviorRule, GroupId, GroupOccupancy, RejectionClass,
    RuleKind,
};
use crate::core::{
    AmbiguousDeliveryReason, DecisionAdmission, EconomicCore, EconomicCoreConfig,
    LocalNotSentReceipt, LocalNotSentReason, UnknownObligationHeld, UnsubmittedOrderView,
};
use crate::error::{EconError, Result};
use crate::event::{Action, DecisionProposal, DomainEvent, DomainEventType, VenueReport};
use crate::fixed::Cash;
use crate::ids::{
    AccountId, ActionIndex, AssetId, DomainId, InstrumentId, LogicalOrderId, Mode, Product,
    RiskDomainId, ScopeId, Side, StrategyId, VenueId,
};
use crate::json::Json;
use crate::perp::{PerpMarginParams, PerpOrderOptions};
use crate::time::{LogicalTime, MonoTime, TimelineId};
use std::collections::{BTreeMap, BTreeSet};

/// Schema of the additive multi-domain snapshot (routing table + shared behavior state).
pub const MULTIDOMAIN_SCHEMA: &str = "myrmeon-multidomain-state/1";
/// Schema of the cross-domain shared behavior owner state.
pub const SHARED_BEHAVIOR_SCHEMA: &str = "myrmeon-shared-behavior-state/1";

/// Journal stream id of one risk-domain lane (same scheme the runtime uses today).
pub fn journal_stream_id(risk_domain: &RiskDomainId) -> String {
    format!("domain:{risk_domain}")
}

fn duration_ns(duration: std::time::Duration) -> u64 {
    duration.as_nanos().min(u64::MAX as u128) as u64
}

fn rule_kind_token(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::InFlightExclusive => "IN_FLIGHT_EXCLUSIVE",
        RuleKind::PositionExclusive => "POSITION_EXCLUSIVE",
        RuleKind::OpportunityExclusive => "OPPORTUNITY_EXCLUSIVE",
    }
}

fn rule_kind_parse(text: &str) -> Result<RuleKind> {
    Ok(match text {
        "IN_FLIGHT_EXCLUSIVE" => RuleKind::InFlightExclusive,
        "POSITION_EXCLUSIVE" => RuleKind::PositionExclusive,
        "OPPORTUNITY_EXCLUSIVE" => RuleKind::OpportunityExclusive,
        other => return Err(EconError::InvalidInput(format!("unknown rule kind {other}"))),
    })
}

fn behavior_rule_to_json(rule: &BehaviorRule) -> Json {
    rule.json_start()
        .set("id", Json::str(rule.id.clone()))
        .set("version", Json::int(rule.version as i64))
        .set("kind", Json::str(rule_kind_token(rule.kind)))
        .set("group", Json::str(rule.group.as_str()))
        .set("scope", Json::str(rule.scope.as_str()))
        .set(
            "members",
            Json::array(
                rule.members
                    .iter()
                    .map(|member| Json::str(member.as_str()))
                    .collect(),
            ),
        )
        .set(
            "assets",
            Json::array(
                rule.assets
                    .iter()
                    .map(|asset| Json::str(asset.as_str()))
                    .collect(),
            ),
        )
        .set(
            "opportunity",
            match &rule.opportunity {
                Some(value) => Json::str(value.clone()),
                None => Json::Null,
            },
        )
}

fn behavior_rule_from_json(value: &Json) -> Result<BehaviorRule> {
    let members = value
        .get("members")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing rule members".into()))?
        .iter()
        .map(|member| {
            StrategyId::new(
                member
                    .as_str()
                    .ok_or_else(|| EconError::InvalidJson("member not a string".into()))?,
            )
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let assets = value
        .get("assets")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing rule assets".into()))?
        .iter()
        .map(|asset| {
            AssetId::new(
                asset
                    .as_str()
                    .ok_or_else(|| EconError::InvalidJson("asset not a string".into()))?,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let opportunity = match value.get("opportunity") {
        None | Some(Json::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| EconError::InvalidJson("opportunity not a string".into()))?
                .to_string(),
        ),
    };
    Ok(BehaviorRule {
        release_when_settled:BehaviorRule::release_from_json(value)?,
        id: value.str_field("id")?.to_string(),
        version: value.int_field("version")? as u64,
        kind: rule_kind_parse(value.str_field("kind")?)?,
        group: GroupId::new(value.str_field("group")?)?,
        scope: ScopeId::new(value.str_field("scope")?)?,
        members,
        assets,
        opportunity,
    })
}

/// One real-account routing key. A lane is one authoritative ledger for exactly one key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DomainRoute {
    pub mode: Mode,
    pub venue: VenueId,
    pub account: AccountId,
    pub product: Product,
}

impl DomainRoute {
    pub fn of(config: &EconomicCoreConfig) -> DomainRoute {
        DomainRoute {
            mode: config.descriptor.mode,
            venue: config.descriptor.venue.clone(),
            account: config.descriptor.account.clone(),
            product: config.descriptor.product,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("mode", Json::str(self.mode.as_str()))
            .set("venue", Json::str(self.venue.as_str()))
            .set("account", Json::str(self.account.as_str()))
            .set("product", Json::str(self.product.as_str()))
    }

    pub fn from_json(value: &Json) -> Result<DomainRoute> {
        Ok(DomainRoute {
            mode: Mode::parse(value.str_field("mode")?)?,
            venue: VenueId::new(value.str_field("venue")?)?,
            account: AccountId::new(value.str_field("account")?)?,
            product: Product::parse(value.str_field("product")?)?,
        })
    }
}

/// One independent economic execution lane: one core, one ledger, one sequence/stream.
#[derive(Debug, Clone)]
pub struct DomainLane {
    route: DomainRoute,
    stream_id: String,
    core: EconomicCore,
}

impl DomainLane {
    pub fn risk_domain(&self) -> &RiskDomainId {
        &self.core.config().descriptor.risk_domain
    }

    pub fn domain_id(&self) -> &DomainId {
        &self.core.config().descriptor.domain_id
    }

    pub fn route(&self) -> &DomainRoute {
        &self.route
    }

    /// Journal stream of this lane; every lane owns a separate durable stream.
    pub fn journal_stream_id(&self) -> &str {
        &self.stream_id
    }

    pub fn core(&self) -> &EconomicCore {
        &self.core
    }

    pub fn core_mut(&mut self) -> &mut EconomicCore {
        &mut self.core
    }

    pub fn seq(&self) -> u64 {
        self.core.seq()
    }

    pub fn financial_revision(&self) -> u64 {
        self.core.financial_revision()
    }

    /// Additive lane snapshot: economic state plus the consumed-trigger identity sidecar.
    pub fn to_state_json(&self) -> Json {
        Json::object()
            .set("risk_domain", Json::str(self.risk_domain().as_str()))
            .set("journal_stream", Json::str(self.stream_id.clone()))
            .set("route", self.route.to_json())
            .set("state", self.core.to_state_json())
            .set(
                "decision_identity",
                self.core.decision_identity_state_json(),
            )
    }
}

/// Admitted decision plus the lane that owns its financial responsibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainAdmission {
    pub risk_domain: RiskDomainId,
    pub admission: DecisionAdmission,
}

/// Per-domain domain-event batch; the caller must keep the streams separate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainEventBatch {
    pub risk_domain: RiskDomainId,
    pub journal_stream_id: String,
    pub events: Vec<DomainEvent>,
}

// ---------------------------------------------------------------------------------------
// I05: authenticated service-facing routing and trusted N-domain installation
// ---------------------------------------------------------------------------------------

/// Identity of one already-authenticated strategy session as presented by the trusted
/// Trading Service transport.
///
/// Worker-declared routing hints are never trusted: a proposal is routed from this
/// authenticated identity (strategy + real account), the proposal's own venue/product/
/// instrument scope and the per-domain authorization table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedSession {
    pub strategy: StrategyId,
    /// Opaque trusted session identity already authenticated by the Service transport.
    pub session_identity: String,
    /// Real account the session was authenticated for (pinned, never self-declared).
    pub account: AccountId,
    /// Authorization generation the session was authorized under.
    pub auth_generation: u64,
}

impl AuthenticatedSession {
    pub fn new(
        strategy: StrategyId,
        session_identity: impl Into<String>,
        account: AccountId,
        auth_generation: u64,
    ) -> Result<AuthenticatedSession> {
        let session_identity = session_identity.into();
        if session_identity.is_empty() || session_identity.len() > 128 {
            return Err(EconError::InvalidInput(
                "invalid authenticated session identity".into(),
            ));
        }
        Ok(AuthenticatedSession {
            strategy,
            session_identity,
            account,
            auth_generation,
        })
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("session_identity", Json::str(self.session_identity.clone()))
            .set("account", Json::str(self.account.as_str()))
            .set(
                "auth_generation",
                Json::int(self.auth_generation as i64),
            )
    }
}

/// What one authenticated strategy is authorized to trade inside one real risk domain.
///
/// An empty `products`/`instruments` set means "every product/instrument of that domain".
/// `can_trade == false` keeps the authorization record (auditability) while refusing new
/// responsibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyDomainAuthorization {
    pub strategy: StrategyId,
    pub products: BTreeSet<Product>,
    pub instruments: BTreeSet<InstrumentId>,
    pub can_trade: bool,
}

impl StrategyDomainAuthorization {
    pub fn full(strategy: StrategyId) -> StrategyDomainAuthorization {
        StrategyDomainAuthorization {
            strategy,
            products: BTreeSet::new(),
            instruments: BTreeSet::new(),
            can_trade: true,
        }
    }

    /// Whether this authorization permits one concrete action scope.
    pub fn permits(
        &self,
        product: Product,
        instrument: &InstrumentId,
    ) -> bool {
        self.can_trade
            && (self.products.is_empty() || self.products.contains(&product))
            && (self.instruments.is_empty() || self.instruments.contains(instrument))
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("strategy", Json::str(self.strategy.as_str()))
            .set(
                "products",
                Json::array(
                    self.products
                        .iter()
                        .map(|product| Json::str(product.as_str()))
                        .collect(),
                ),
            )
            .set(
                "instruments",
                Json::array(
                    self.instruments
                        .iter()
                        .map(|instrument| Json::str(instrument.as_str()))
                        .collect(),
                ),
            )
            .set("can_trade", Json::Bool(self.can_trade))
    }

    pub fn from_json(value: &Json) -> Result<StrategyDomainAuthorization> {
        let products = match value.get("products") {
            None | Some(Json::Null) => Vec::new(),
            Some(items) => items
                .as_array()
                .ok_or_else(|| EconError::InvalidJson("authorization products not an array".into()))?
                .iter()
                .map(|item| {
                    Product::parse(item.as_str().ok_or_else(|| {
                        EconError::InvalidJson("authorization product not a string".into())
                    })?)
                })
                .collect::<Result<Vec<_>>>()?,
        };
        let instruments = match value.get("instruments") {
            None | Some(Json::Null) => Vec::new(),
            Some(items) => items
                .as_array()
                .ok_or_else(|| {
                    EconError::InvalidJson("authorization instruments not an array".into())
                })?
                .iter()
                .map(|item| {
                    InstrumentId::new(item.as_str().ok_or_else(|| {
                        EconError::InvalidJson("authorization instrument not a string".into())
                    })?)
                })
                .collect::<Result<Vec<_>>>()?,
        };
        Ok(StrategyDomainAuthorization {
            strategy: StrategyId::new(value.str_field("strategy")?)?,
            products: products.into_iter().collect(),
            instruments: instruments.into_iter().collect(),
            can_trade: value.bool_field("can_trade")?,
        })
    }
}

/// One trusted domain installation batch entry.
///
/// Everything here is installed through the single-writer economic path: the domain core
/// itself, its strategy authorizations, opening balances, per-strategy allocations,
/// inventory, per-domain behavior rules and (for a perpetual domain) the margin parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDomainConfig {
    pub config: EconomicCoreConfig,
    pub authorizations: Vec<StrategyDomainAuthorization>,
    /// Opening balances installed through the management path: `(asset, amount)`.
    pub balances: Vec<(AssetId, Cash)>,
    /// Per-strategy free cash: `(strategy, asset, amount)`.
    pub allocations: Vec<(StrategyId, AssetId, Cash)>,
    /// Per-strategy inventory: `(strategy, asset, qty, cost)`.
    pub inventories: Vec<(StrategyId, AssetId, Cash, Cash)>,
    /// Domain-local behavior rules (the same-domain coordinator).
    pub rules: Vec<BehaviorRule>,
    /// Perpetual margin parameters (perpetual domains only).
    pub perp_params: Option<PerpMarginParams>,
}

impl TrustedDomainConfig {
    pub fn new(config: EconomicCoreConfig) -> TrustedDomainConfig {
        TrustedDomainConfig {
            config,
            authorizations: Vec::new(),
            balances: Vec::new(),
            allocations: Vec::new(),
            inventories: Vec::new(),
            rules: Vec::new(),
            perp_params: None,
        }
    }

    pub fn with_authorization(mut self, authorization: StrategyDomainAuthorization) -> Self {
        self.authorizations.push(authorization);
        self
    }

    pub fn with_balance(mut self, asset: AssetId, amount: Cash) -> Self {
        self.balances.push((asset, amount));
        self
    }

    pub fn with_allocation(mut self, strategy: StrategyId, asset: AssetId, amount: Cash) -> Self {
        self.allocations.push((strategy, asset, amount));
        self
    }

    pub fn with_inventory(
        mut self,
        strategy: StrategyId,
        asset: AssetId,
        qty: Cash,
        cost: Cash,
    ) -> Self {
        self.inventories.push((strategy, asset, qty, cost));
        self
    }

    pub fn with_rules(mut self, rules: Vec<BehaviorRule>) -> Self {
        self.rules = rules;
        self
    }

    pub fn with_perp_params(mut self, params: PerpMarginParams) -> Self {
        self.perp_params = Some(params);
        self
    }
}

/// Independent progress snapshot of one risk-domain lane.
///
/// There is deliberately no aggregate economic sequence: every lane advances its own
/// sequence/stream/epoch/ledger/authorization, so a slow or failed lane cannot hold
/// another lane's economic turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneProgress {
    pub risk_domain: RiskDomainId,
    pub domain_id: DomainId,
    pub journal_stream_id: String,
    pub route: DomainRoute,
    pub seq: u64,
    pub financial_revision: u64,
    pub stream_epoch: u64,
    pub auth_generation: u64,
    pub stopped: bool,
    pub pending_events: usize,
}

impl LaneProgress {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("risk_domain", Json::str(self.risk_domain.as_str()))
            .set("domain_id", Json::str(self.domain_id.as_str()))
            .set("journal_stream", Json::str(self.journal_stream_id.clone()))
            .set("route", self.route.to_json())
            .set("seq", Json::int(self.seq as i64))
            .set(
                "financial_revision",
                Json::int(self.financial_revision as i64),
            )
            .set("stream_epoch", Json::int(self.stream_epoch as i64))
            .set(
                "auth_generation",
                Json::int(self.auth_generation as i64),
            )
            .set("stopped", Json::Bool(self.stopped))
            .set("pending_events", Json::int(self.pending_events as i64))
    }
}

/// Aggregate multi-domain lane/coordination counters (observability only, not economics).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiDomainMetrics {
    pub domains: usize,
    pub routed_decisions: u64,
    pub auto_routed_decisions: u64,
    /// Decisions routed through the authenticated strategy/account/authorization path.
    pub authenticated_routed_decisions: u64,
    /// Decisions admitted with no shared owner invocation (no rule configured).
    pub zero_coordination_decisions: u64,
    /// Decisions whose shared group occupancy was committed by the serial owner.
    pub cross_domain_turns: u64,
    pub coordination_checks: u64,
    pub coordination_conflicts: u64,
    /// Time from admission entry to the serial shared-owner turn start.
    pub coordination_wait_ns_total: u64,
    pub coordination_wait_ns_max: u64,
    /// Serial shared-owner check/commit turn duration.
    pub coordination_turn_ns_total: u64,
    pub coordination_turn_ns_max: u64,
    /// Never incremented: the serial owner has no retry/contention business path.
    pub engineering_retries: u64,
    pub rejection_codes: BTreeMap<String, u64>,
    pub admission_turn_ns_total: u64,
    pub admission_turn_ns_max: u64,
    /// Measured lateness of admitted decisions versus their original cut deadline.
    pub admission_deadline_late_ns_total: u64,
    pub admission_deadline_late_ns_max: u64,
}

/// The measured/reported cross-domain coordination state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoordinationReport {
    pub configured: bool,
    pub rules: usize,
    pub occupied_groups: usize,
    pub checks: u64,
    pub turns: u64,
    pub conflicts: u64,
    pub wait_ns_total: u64,
    pub wait_ns_max: u64,
    pub turn_ns_total: u64,
    pub turn_ns_max: u64,
    pub engineering_retries: u64,
    pub rejection_codes: BTreeMap<String, u64>,
    /// Deadlines/original-cut expiry are measured, never disguised as contention.
    pub admission_deadline_late_ns_total: u64,
    pub admission_deadline_late_ns_max: u64,
}

impl CoordinationReport {
    /// Codes reported as engineering contention. Empty by construction: contention is
    /// measured as wait/turn latency, never returned as a business disposition.
    pub fn engineering_codes(&self) -> Vec<String> {
        self.rejection_codes
            .keys()
            .filter(|code| classify_rejection_code(code) == RejectionClass::Engineering)
            .cloned()
            .collect()
    }
}

/// A Parent behavior rule whose group is adjudicated across several real risk domains by
/// one serial shared owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossDomainRule {
    pub rule: BehaviorRule,
    /// Real risk domains whose turns this rule spans. Must be hosted by this service.
    pub domains: BTreeSet<RiskDomainId>,
}

impl CrossDomainRule {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("rule", behavior_rule_to_json(&self.rule))
            .set(
                "domains",
                Json::array(
                    self.domains
                        .iter()
                        .map(|domain| Json::str(domain.as_str()))
                        .collect(),
                ),
            )
    }

    pub fn from_json(value: &Json) -> Result<CrossDomainRule> {
        let domains = value
            .get("domains")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing rule domains".into()))?
            .iter()
            .map(|domain| {
                RiskDomainId::new(
                    domain
                        .as_str()
                        .ok_or_else(|| EconError::InvalidJson("domain not a string".into()))?,
                )
            })
            .collect::<Result<BTreeSet<_>>>()?;
        Ok(CrossDomainRule {
            rule: behavior_rule_from_json(
                value
                    .get("rule")
                    .ok_or_else(|| EconError::InvalidJson("missing rule".into()))?,
            )?,
            domains,
        })
    }
}

/// One prepared group occupancy delta of the shared owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedDelta {
    pub settling_order: Option<LogicalOrderId>,
    pub domain: RiskDomainId,
    pub group: GroupId,
    pub rule_kind: RuleKind,
    pub strategy: StrategyId,
    pub in_flight: Option<LogicalOrderId>,
    pub position: Option<(AssetId, Side)>,
    pub opportunity: Option<String>,
}

/// Prepared (validated, not yet committed) shared-group delta set for one decision.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SharedPlan {
    pub deltas: Vec<SharedDelta>,
}

impl SharedPlan {
    pub fn is_empty(&self) -> bool {
        self.deltas.is_empty()
    }
}

/// Single serial owner of cross-domain behavior groups.
///
/// The owner never touches a ledger, sequence or authorization: it only admits/rejects
/// shared group occupancy, so lanes keep independent economic state. There is deliberately
/// no cross-ledger commit: a decision is installed in exactly one lane.
#[derive(Debug, Clone, Default)]
pub struct SharedBehaviorOwner {
    rules: Vec<CrossDomainRule>,
    occupancy: BTreeMap<GroupId, GroupOccupancy>,
    checks: u64,
    turns: u64,
    conflicts: u64,
}

impl SharedBehaviorOwner {
    pub fn new() -> SharedBehaviorOwner {
        SharedBehaviorOwner::default()
    }

    pub fn install_rules(&mut self, rules: Vec<CrossDomainRule>) -> Result<()> {
        let mut seen = BTreeSet::new();
        for rule in &rules {
            if !seen.insert(rule.rule.id.clone()) {
                return Err(EconError::DuplicateConflict {
                    key: format!("cross-domain behavior rule {}", rule.rule.id),
                });
            }
            if rule.rule.members.is_empty() {
                return Err(EconError::InvalidInput(
                    "cross-domain behavior rule without members".into(),
                ));
            }
            if rule.domains.is_empty() {
                return Err(EconError::InvalidInput(
                    "cross-domain behavior rule without risk domains".into(),
                ));
            }
            if rule.rule.kind == RuleKind::OpportunityExclusive
                && rule.rule.opportunity.is_none()
            {
                return Err(EconError::InvalidInput(
                    "cross-domain opportunity rule without opportunity id".into(),
                ));
            }
        }
        // Management-path safety: never orphan live shared occupancy.
        let mut installed: BTreeMap<&GroupId, Vec<RuleKind>> = BTreeMap::new();
        for rule in &rules {
            installed
                .entry(&rule.rule.group)
                .or_default()
                .push(rule.rule.kind);
        }
        let keeps = |group: &GroupId, kind: RuleKind| {
            installed
                .get(group)
                .map(|kinds| kinds.contains(&kind))
                .unwrap_or(false)
        };
        for (group, occupancy) in &self.occupancy {
            if (!occupancy.in_flight.is_empty() && !keeps(group, RuleKind::InFlightExclusive))
                || (!occupancy.positions.is_empty()
                    && !keeps(group, RuleKind::PositionExclusive))
                || ((!occupancy.opportunities.is_empty() || !occupancy.settling_opportunities.is_empty())
                    && !keeps(group, RuleKind::OpportunityExclusive))
            {
                return Err(EconError::Conflict {
                    what: "cross-domain rule update would orphan live occupancy",
                });
            }
        }
        self.rules = rules;
        Ok(())
    }

    pub fn rules(&self) -> &[CrossDomainRule] {
        &self.rules
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn occupied_groups(&self) -> usize {
        self.occupancy
            .values()
            .filter(|occupancy| {
                !occupancy.in_flight.is_empty()
                    || !occupancy.positions.is_empty()
                    || !occupancy.opportunities.is_empty() || !occupancy.settling_opportunities.is_empty()
            })
            .count()
    }

    pub fn rule_applies(
        rule: &CrossDomainRule,
        domain: &RiskDomainId,
        intent: &BehaviorIntent,
    ) -> bool {
        if !rule.domains.contains(domain)
            || !rule.rule.members.contains(&intent.strategy)
        {
            return false;
        }
        // Cross-domain rules are Parent contracts over the declared domain set; the
        // per-domain `scope` string is informational here (the same-domain coordinator
        // still enforces scope inside each core turn).
        match rule.rule.kind {
            RuleKind::InFlightExclusive => true,
            RuleKind::PositionExclusive => rule.rule.assets.contains(&intent.asset),
            RuleKind::OpportunityExclusive => match (&rule.rule.opportunity, &intent.opportunity) {
                (Some(rule_opportunity), Some(intent_opportunity)) => {
                    rule_opportunity == intent_opportunity
                }
                _ => false,
            },
        }
    }

    /// Validate a shared-group delta set against current occupancy without mutating state.
    pub fn prepare(
        &mut self,
        domain: &RiskDomainId,
        intents: &[BehaviorIntent],
    ) -> std::result::Result<SharedPlan, EconError> {
        self.prepare_active(domain, intents, true, true)
    }

    /// Replay retains an accepted position/opportunity claim, but a completed
    /// terminal order no longer occupies the pure in-flight rule.
    pub fn restore_claim(&mut self, domain: &RiskDomainId, intent: &BehaviorIntent, in_flight: bool) -> Result<()> {
        let plan = self.prepare_active(domain, std::slice::from_ref(intent), in_flight, true)?;
        self.commit(&plan);
        Ok(())
    }

    /// Recovery takes positions directly from the final ledger and outstanding orders.
    pub fn restore_nonposition_claim(&mut self,domain:&RiskDomainId,intent:&BehaviorIntent,in_flight:bool)->Result<()> {
        for rule in self.rules.iter().filter(|r| Self::rule_applies(r, domain, intent)) {
            let occupancy = self.occupancy.entry(rule.rule.group.clone()).or_default();
            if rule.rule.kind == RuleKind::OpportunityExclusive && !rule.rule.release_when_settled {
                let key = intent.opportunity.as_ref().expect("applicable opportunity rule");
                if occupancy.opportunities.get(key).is_some_and(|owner| owner != &intent.strategy) {
                    return Err(EconError::Conflict { what: "ambiguous persistent opportunity owner" });
                }
                occupancy.opportunities.insert(key.clone(), intent.strategy.clone());
            } else {
                occupancy.observe_order(&rule.rule, intent, in_flight);
            }
        }
        Ok(())
    }

    fn prepare_active(&mut self, domain: &RiskDomainId, intents: &[BehaviorIntent], in_flight: bool, position:bool) -> Result<SharedPlan> {
        self.checks += 1;
        let mut deltas: Vec<SharedDelta> = Vec::new();
        for intent in intents {
            for rule in &self.rules {
                if (!in_flight && rule.rule.release_when_settled) || (!position && rule.rule.kind==RuleKind::PositionExclusive) || (!in_flight && rule.rule.kind == RuleKind::InFlightExclusive) || !Self::rule_applies(rule, domain, intent) {
                    continue;
                }
                let delta = match rule.rule.kind {
                    RuleKind::InFlightExclusive => SharedDelta {
                        settling_order:None,
                        domain:domain.clone(),
                        group: rule.rule.group.clone(),
                        rule_kind: rule.rule.kind,
                        strategy: intent.strategy.clone(),
                        in_flight: intent.order,
                        position: None,
                        opportunity: None,
                    },
                    RuleKind::PositionExclusive => SharedDelta {
                        settling_order:None,
                        domain:domain.clone(),
                        group: rule.rule.group.clone(),
                        rule_kind: rule.rule.kind,
                        strategy: intent.strategy.clone(),
                        in_flight: None,
                        position: Some((intent.asset.clone(), intent.side)),
                        opportunity: None,
                    },
                    RuleKind::OpportunityExclusive => SharedDelta {
                        settling_order:if rule.rule.release_when_settled {intent.order} else {None},
                        domain:domain.clone(),
                        group: rule.rule.group.clone(),
                        rule_kind: rule.rule.kind,
                        strategy: intent.strategy.clone(),
                        in_flight: None,
                        position: None,
                        opportunity: intent.opportunity.clone(),
                    },
                };
                deltas.push(delta);
            }
        }
        // Validate the whole decision's delta set (current occupancy + this plan).
        let mut planned: BTreeMap<GroupId, GroupOccupancy> = BTreeMap::new();
        for delta in &deltas {
            let entry = planned.entry(delta.group.clone()).or_default();
            if let Some(order) = delta.in_flight {
                // IN_FLIGHT_EXCLUSIVE: the group may hold in-flight behavior only for one
                // strategy. The same strategy may keep several legal in-flight orders.
                let held = self
                    .occupancy
                    .get(&delta.group)
                    .map(|occupancy| {
                        occupancy
                            .in_flight
                            .values()
                            .any(|holder| holder != &delta.strategy)
                    })
                    .unwrap_or(false);
                if held {
                    self.conflicts += 1;
                    return Err(EconError::Conflict {
                        what: "cross-domain in-flight group occupied",
                    });
                }
                if entry
                    .in_flight
                    .values()
                    .any(|holder| holder != &delta.strategy)
                {
                    self.conflicts += 1;
                    return Err(EconError::Conflict {
                        what: "cross-domain in-flight group conflict within one decision",
                    });
                }
                entry.in_flight.insert(order, delta.strategy.clone());
            }
            if let Some(key) = &delta.position {
                if self.occupancy.get(&delta.group).is_some_and(|o|o.other_position(&key.0,key.1,&delta.strategy)) || entry.other_position(&key.0,key.1,&delta.strategy) {
                    self.conflicts+=1;
                    return Err(EconError::Conflict{what:"cross-domain position group occupied"});
                }
                entry.position(&key.0,key.1,&delta.strategy,Some(&delta.domain),true);
            }
            if let Some(opportunity) = &delta.opportunity {
                if self.occupancy.get(&delta.group).is_some_and(|o|o.opportunity_conflict(opportunity,&delta.strategy))
                    || entry.opportunity_conflict(opportunity,&delta.strategy) {
                    self.conflicts+=1;
                    return Err(EconError::Conflict{what:"cross-domain opportunity group occupied"});
                }
                if let Some(order)=delta.settling_order {
                    entry.observe_opportunity(opportunity,order,&delta.strategy,true);
                } else {entry.opportunities.insert(opportunity.clone(),delta.strategy.clone());}
            }
        }
        Ok(SharedPlan { deltas })
    }

    /// Apply a validated plan. Infallible: all conflicts were checked in `prepare`.
    pub fn commit(&mut self, plan: &SharedPlan) {
        for delta in &plan.deltas {
            let entry = self.occupancy.entry(delta.group.clone()).or_default();
            if let Some(order) = delta.in_flight {
                entry.in_flight.insert(order, delta.strategy.clone());
            }
            if let Some(key) = &delta.position {
                entry.position(&key.0,key.1,&delta.strategy,Some(&delta.domain),true);
            }
            if let Some(opportunity) = &delta.opportunity {
                if let Some(order)=delta.settling_order {
                    entry.observe_opportunity(opportunity,order,&delta.strategy,true);
                } else {entry.opportunities.insert(opportunity.clone(),delta.strategy.clone());}
            }
        }
        self.turns += 1;
    }

    /// Release a pure in-flight occupancy (terminal / proven-not-sent order).
    pub fn release_order(&mut self, order: LogicalOrderId) {
        for occupancy in self.occupancy.values_mut() {
            occupancy.in_flight.remove(&order);
        }
    }

    /// Position occupancy is released only when the position is genuinely flat.
    pub fn release_position(&mut self, strategy: &StrategyId, asset: &AssetId, side: Side) {
        for occupancy in self.occupancy.values_mut() {
            occupancy.positions.retain(|(a,s,owner,_)| a!=asset || *s!=side || owner!=strategy);
        }
    }

    pub fn observe_positions(&mut self,domain:&RiskDomainId, claims:&[(BehaviorIntent,bool);2]) {
        for (intent,held) in claims {
            for rule in &self.rules {
                if rule.rule.kind==RuleKind::PositionExclusive && Self::rule_applies(rule,domain,intent) {
                    self.occupancy.entry(rule.rule.group.clone()).or_default().position(&intent.asset,intent.side,&intent.strategy,Some(domain),*held);
                }
            }
        }
    }

    pub fn observe_order(&mut self, domain: &RiskDomainId, intent: &BehaviorIntent, held: bool) {
        for rule in &self.rules {
            if Self::rule_applies(rule, domain, intent) {
                self.occupancy.entry(rule.rule.group.clone()).or_default().observe_order(&rule.rule, intent, held);
            }
        }
    }

    pub fn release_opportunity(&mut self, opportunity: &str, strategy: &StrategyId) {
        for occupancy in self.occupancy.values_mut() {
            if occupancy.opportunities.get(opportunity) == Some(strategy) {
                occupancy.opportunities.remove(opportunity);
            }
        }
    }

    pub fn checks(&self) -> u64 {
        self.checks
    }

    pub fn turns(&self) -> u64 {
        self.turns
    }

    pub fn conflicts(&self) -> u64 {
        self.conflicts
    }

    pub fn to_state_json(&self) -> Json {
        let rules = self
            .rules
            .iter()
            .map(CrossDomainRule::to_json)
            .collect::<Vec<_>>();
        let occupancy = self
            .occupancy
            .iter()
            .map(|(group, entry)| {
                let in_flight = entry
                    .in_flight
                    .iter()
                    .map(|(order, strategy)| {
                        Json::object()
                            .set("order", Json::str(order.hex()))
                            .set("strategy", Json::str(strategy.as_str()))
                    })
                    .collect::<Vec<_>>();
                let positions=entry.positions_json();
                let opportunities=entry.opportunity_json();
                Json::object()
                    .set("group", Json::str(group.as_str()))
                    .set("in_flight", Json::array(in_flight))
                    .set("positions", positions)
                    .set("opportunities", Json::array(opportunities))
            })
            .collect::<Vec<_>>();
        Json::object()
            .set("schema", Json::str(SHARED_BEHAVIOR_SCHEMA))
            .set("rules", Json::array(rules))
            .set("occupancy", Json::array(occupancy))
            .set("checks", Json::int(self.checks as i64))
            .set("turns", Json::int(self.turns as i64))
            .set("conflicts", Json::int(self.conflicts as i64))
    }

    pub fn from_state_json(value: &Json) -> Result<SharedBehaviorOwner> {
        if value.str_field("schema")? != SHARED_BEHAVIOR_SCHEMA {
            return Err(EconError::Unsupported("shared behavior state schema"));
        }
        let mut rules = Vec::new();
        for rule in value
            .get("rules")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing cross-domain rules".into()))?
        {
            rules.push(CrossDomainRule::from_json(rule)?);
        }
        let mut owner = SharedBehaviorOwner::new();
        owner.install_rules(rules)?;
        for entry in value
            .get("occupancy")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing shared occupancy".into()))?
        {
            let group = GroupId::new(entry.str_field("group")?)?;
            let mut occupancy = GroupOccupancy::default();
            for item in entry
                .get("in_flight")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing shared in_flight".into()))?
            {
                let order = LogicalOrderId(crate::ids::Digest::parse_hex(
                    item.str_field("order")?,
                )?);
                let strategy = StrategyId::new(item.str_field("strategy")?)?;
                occupancy.in_flight.insert(order, strategy);
            }
            for item in entry
                .get("positions")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing shared positions".into()))?
            {
                let asset = AssetId::new(item.str_field("asset")?)?;
                let side = Side::parse(item.str_field("side")?)?;
                let strategy = StrategyId::new(item.str_field("strategy")?)?;
                let domain=item.get("risk_domain").map(|v|v.as_str().ok_or_else(||EconError::InvalidJson("claim domain".into())).and_then(crate::ids::RiskDomainId::new)).transpose()?;
                occupancy.position(&asset,side,&strategy,domain.as_ref(),true);
            }
            for item in entry
                .get("opportunities")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing shared opportunities".into()))?
            {
                occupancy.restore_opportunity(item)?;
            }
            owner.occupancy.insert(group, occupancy);
        }
        owner.checks = value.int_field("checks")? as u64;
        owner.turns = value.int_field("turns")? as u64;
        owner.conflicts = value.int_field("conflicts")? as u64;
        Ok(owner)
    }
}

/// Multi-risk-domain execution owner for one trusted Trading Service.
///
/// All lanes are independent economic owners; this type is only a routing/admission facade
/// plus the optional serial cross-domain behavior owner. It holds no global economic queue,
/// no shared sequence and no second copy of any ledger.
#[derive(Debug, Clone)]
pub struct MultiDomain {
    service_id: String,
    timeline: TimelineId,
    /// Execution mode of this trusted service; fixed by the first installed lane.
    mode: Option<Mode>,
    lanes: BTreeMap<RiskDomainId, DomainLane>,
    routes: BTreeMap<DomainRoute, RiskDomainId>,
    /// Trusted per-domain strategy authorizations (never derived from Worker claims).
    authorizations: BTreeMap<RiskDomainId, BTreeMap<StrategyId, StrategyDomainAuthorization>>,
    shared: SharedBehaviorOwner,
    metrics: MultiDomainMetrics,
}

// A quote can unblock several previously observed fills. Project the final
// state of each additional order once, even when it had multiple pending fills.
fn additional_fill_orders(events: &[DomainEvent], reported: Option<LogicalOrderId>) -> BTreeSet<LogicalOrderId> {
    events.iter()
        .filter(|event| event.event_type == DomainEventType::FillApplied && event.order_ref != reported)
        .filter_map(|event| event.order_ref)
        .collect()
}

impl MultiDomain {
    pub fn new(service_id: impl Into<String>, timeline: TimelineId) -> Result<MultiDomain> {
        let service_id = service_id.into();
        if service_id.is_empty()
            || service_id.len() > 128
            || !service_id.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/')
            })
        {
            return Err(EconError::InvalidInput(
                "invalid trading service identity".into(),
            ));
        }
        Ok(MultiDomain {
            service_id,
            timeline,
            mode: None,
            lanes: BTreeMap::new(),
            routes: BTreeMap::new(),
            authorizations: BTreeMap::new(),
            shared: SharedBehaviorOwner::new(),
            metrics: MultiDomainMetrics::default(),
        })
    }

    pub fn service_id(&self) -> &str {
        &self.service_id
    }

    pub fn timeline(&self) -> &TimelineId {
        &self.timeline
    }

    /// Execution mode fixed by the first installed lane (never mixes modes/runs).
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// Install a fresh independent lane. The real-account routing key must be unique.
    pub fn install_lane(&mut self, config: EconomicCoreConfig) -> Result<RiskDomainId> {
        let core = EconomicCore::new(config, self.timeline.clone())?;
        self.install_core_lane(core)
    }

    /// Install an already constructed/restored core as an independent lane.
    pub fn install_core_lane(&mut self, core: EconomicCore) -> Result<RiskDomainId> {
        if core.timeline() != &self.timeline {
            return Err(EconError::ClockNamespace {
                expected: self.timeline.as_str().to_string(),
                observed: core.timeline().as_str().to_string(),
            });
        }
        let lane_mode = core.config().descriptor.mode;
        match self.mode {
            Some(mode) if mode != lane_mode => {
                return Err(EconError::ModeViolation {
                    expected: mode.as_str().to_string(),
                    observed: lane_mode.as_str().to_string(),
                })
            }
            None => self.mode = Some(lane_mode),
            _ => {}
        }
        let risk_domain = core.config().descriptor.risk_domain.clone();
        let route = DomainRoute::of(core.config());
        if self.routes.contains_key(&route) {
            // Same real venue/account/product must share ONE authoritative ledger. A
            // different risk_domain id, client namespace or API key alias is not isolation.
            return Err(EconError::Unsupported(
                "two economic domains for one real account ledger",
            ));
        }
        if self.lanes.contains_key(&risk_domain) {
            return Err(EconError::DuplicateConflict {
                key: format!("risk domain {risk_domain}"),
            });
        }
        let lane = DomainLane {
            route: route.clone(),
            stream_id: journal_stream_id(&risk_domain),
            core,
        };
        self.routes.insert(route, risk_domain.clone());
        self.lanes.insert(risk_domain.clone(), lane);
        self.metrics.domains = self.lanes.len();
        Ok(risk_domain)
    }

    // ---------------------------------------------------------------------------------
    // I05: trusted N-domain installation and per-domain authorization
    // ---------------------------------------------------------------------------------

    /// Install N real risk domains atomically from trusted configuration.
    ///
    /// Every entry is validated and installed on a clone first (real-account route
    /// uniqueness, mode consistency, opening balances/allocations, per-domain rules, perp
    /// margin parameters, strategy authorizations, then optional cross-domain Parent
    /// rules). Any failure leaves the current runtime exactly unchanged: no partial domain,
    /// authorization, balance or rule set is installed. The runtime re-runs this on restart
    /// with the same trusted configuration; durable state is restored separately through
    /// [`Self::to_state_json`]/[`Self::from_state_json`].
    pub fn install_trusted_domains(
        &mut self,
        installs: Vec<TrustedDomainConfig>,
        cross_domain_rules: Vec<CrossDomainRule>,
    ) -> Result<Vec<RiskDomainId>> {
        if installs.is_empty() {
            return Err(EconError::InvalidInput(
                "trusted domain installation batch is empty".into(),
            ));
        }
        let mut candidate = self.clone();
        let mut domains = Vec::new();
        for install in installs {
            let TrustedDomainConfig {
                config,
                authorizations,
                balances,
                allocations,
                inventories,
                rules,
                perp_params,
            } = install;
            let core = EconomicCore::new(config, candidate.timeline.clone())?;
            let risk_domain = candidate.install_core_lane(core)?;
            for (asset, amount) in &balances {
                candidate.install_balance(&risk_domain, asset, *amount)?;
            }
            for (strategy, asset, amount) in &allocations {
                candidate.allocate(&risk_domain, strategy, asset, *amount)?;
            }
            for (strategy, asset, qty, cost) in &inventories {
                candidate.allocate_inventory(&risk_domain, strategy, asset, *qty, *cost)?;
            }
            if let Some(params) = perp_params {
                candidate.set_perp_margin_params(&risk_domain, params)?;
            }
            if !rules.is_empty() {
                candidate.install_rules(&risk_domain, rules)?;
            }
            for authorization in authorizations {
                candidate.install_strategy_authorization(&risk_domain, authorization)?;
            }
            domains.push(risk_domain);
        }
        if !cross_domain_rules.is_empty() {
            candidate.install_cross_domain_rules(cross_domain_rules)?;
        }
        *self = candidate;
        Ok(domains)
    }

    /// Install/replace the trusted trade authorization of one strategy inside one domain.
    pub fn install_strategy_authorization(
        &mut self,
        domain: &RiskDomainId,
        authorization: StrategyDomainAuthorization,
    ) -> Result<()> {
        let lane = self.lanes.get(domain).ok_or(EconError::NotFound { what: "risk domain" })?;
        let entry = self.authorizations.entry(domain.clone()).or_default();
        if entry.contains_key(&authorization.strategy) {
            return Err(EconError::DuplicateConflict {
                key: format!("strategy authorization for domain {domain}"),
            });
        }
        let books = lane.core.perp_books();
        if !books.is_empty() {
            if authorization.instruments.len() != 1 || authorization.instruments.iter().any(|i| books.get(i) != Some(&authorization.strategy)) {
                return Err(EconError::Unsupported("perpetual strategy outside fixed book"));
            }
        } else if lane.core.is_perp() && (!entry.is_empty()
            || lane.core.ledger().strategies().any(|(owner, _)| owner != &authorization.strategy)) {
            return Err(EconError::Unsupported("one authorized strategy per real perpetual margin account"));
        }
        entry.insert(authorization.strategy.clone(), authorization);
        Ok(())
    }

    /// Trusted authorization record of one strategy in one domain.
    pub fn authorization(
        &self,
        domain: &RiskDomainId,
        strategy: &StrategyId,
    ) -> Option<&StrategyDomainAuthorization> {
        self.authorizations
            .get(domain)
            .and_then(|entry| entry.get(strategy))
    }

    /// Extend only the owner bound to the confirmed pair.
    pub fn extend_controlled_pair(&mut self,domain:&RiskDomainId,strategy:&StrategyId, pair:&crate::core::IntervalPair)->Result<()> {
        if !self.core(domain).is_some_and(|c|c.registered_for(strategy,pair)){
            return Err(EconError::Unsupported("unconfirmed rolling extension"));
        }
        let a=self.authorizations.get_mut(domain).and_then(|rows|rows.get_mut(strategy))
            .filter(|a|!a.instruments.is_empty()).ok_or(EconError::Unsupported("missing scoped rolling authorization"))?;
        a.instruments.extend(pair.instruments.iter().cloned());
        Ok(())
    }
    /// Strategies explicitly authorized to trade in one domain.
    pub fn authorized_strategies(&self, domain: &RiskDomainId) -> Vec<StrategyId> {
        self.authorizations
            .get(domain)
            .map(|entry| entry.keys().cloned().collect())
            .unwrap_or_default()
    }

    // ---------------------------------------------------------------------------------
    // I05: authenticated routing (never trusts a Worker-declared domain)
    // ---------------------------------------------------------------------------------

    /// Resolve the unique real risk domain for an authenticated strategy session.
    ///
    /// The routing key is the authenticated session identity (strategy + real account +
    /// auth generation), the proposal's own venue/product/instrument action scope and the
    /// trusted per-domain authorization table. A caller-declared domain is never accepted:
    /// zero matching domains, a stale session generation or a scope outside the strategy
    /// authorization is rejected; several matching domains are rejected as ambiguous
    /// rather than guessed.
    pub fn route_authenticated(
        &self,
        session: &AuthenticatedSession,
        proposal: &DecisionProposal,
    ) -> Result<RiskDomainId> {
        if session.strategy != proposal.strategy_instance {
            return Err(EconError::InvalidInput(
                "proposal strategy does not match the authenticated session".into(),
            ));
        }
        if proposal.auth_generation != session.auth_generation {
            return Err(EconError::StaleGeneration {
                expected: session.auth_generation,
                observed: proposal.auth_generation,
            });
        }
        let mut candidates = BTreeSet::new();
        for (domain, lane) in &self.lanes {
            let descriptor = &lane.core().config().descriptor;
            if &descriptor.account != &session.account {
                continue;
            }
            if lane.core().auth_generation() != session.auth_generation {
                continue;
            }
            let Some(authorization) = self.authorization(domain, &session.strategy) else {
                continue;
            };
            let mut matches = true;
            for action in &proposal.actions {
                match action {
                    Action::PlaceIoc {
                        venue,
                        instrument,
                        product,
                        ..
                    } | Action::BuyFakBudget { venue, instrument, product, .. }
                    | Action::PlaceNative { venue, instrument, product, .. } => {
                        if &descriptor.venue != venue
                            || lane.core().instrument_base(instrument).is_none()
                            || descriptor.product != *product
                            || !authorization.permits(*product, instrument)
                        {
                            matches = false;
                        }
                    }
                    Action::Cancel {
                        venue,
                        instrument,
                        target,
                    } => {
                        if &descriptor.venue != venue
                            || lane.core().instrument_base(instrument).is_none()
                            || !lane
                                .core()
                                .order(target)
                                .is_some_and(|order| order.strategy == session.strategy)
                            || !authorization.permits(descriptor.product, instrument)
                        {
                            matches = false;
                        }
                    }
                    Action::NoOrder => {}
                }
            }
            if matches {
                candidates.insert(domain.clone());
            }
        }
        match candidates.len() {
            1 => Ok(candidates.into_iter().next().expect("one candidate")),
            0 => Err(EconError::NotFound {
                what: "authorized real-account risk domain route",
            }),
            _ => Err(EconError::Unsupported(
                "ambiguous authorized risk domain route",
            )),
        }
    }

    /// Route a proposal by authenticated identity and admit it in exactly one lane.
    pub fn admit_authenticated(
        &mut self,
        session: &AuthenticatedSession,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<crate::fixed::Price>,
    ) -> Result<DomainAdmission> {
        let domain = self.route_authenticated(session, proposal)?;
        let admission = self.admit(&domain, proposal, logical, mono, reference_price)?;
        self.metrics.authenticated_routed_decisions += 1;
        Ok(DomainAdmission {
            risk_domain: domain,
            admission,
        })
    }

    pub fn admit_authenticated_prices(
        &mut self,
        session: &AuthenticatedSession,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        prices: &BTreeMap<InstrumentId, crate::fixed::Price>,
        original_deadline_mono: Option<i64>,
    ) -> Result<DomainAdmission> {
        self.admit_authenticated_books(session, proposal, logical, mono, prices, &Default::default(), original_deadline_mono)
    }

    pub fn admit_authenticated_books(
        &mut self,
        session: &AuthenticatedSession,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        prices: &BTreeMap<InstrumentId, crate::fixed::Price>,
        books: &BTreeMap<InstrumentId, crate::event::MarketCut>,
        original_deadline_mono: Option<i64>,
    ) -> Result<DomainAdmission> {
        let domain = self.route_authenticated(session, proposal)?;
        let admission = self.admit_with_options(&domain, proposal, logical, mono, |symbol| prices.get(symbol).copied(), &[],original_deadline_mono, books)?;
        self.metrics.authenticated_routed_decisions += 1;
        Ok(DomainAdmission {
            risk_domain: domain,
            admission,
        })
    }

    /// Route a perpetual proposal by authenticated identity and admit it in one lane.
    pub fn admit_authenticated_perp(
        &mut self,
        session: &AuthenticatedSession,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<crate::fixed::Price>,
        options: &[PerpOrderOptions],
    ) -> Result<DomainAdmission> {
        let domain = self.route_authenticated(session, proposal)?;
        let admission = self.admit_perp(
            &domain,
            proposal,
            logical,
            mono,
            reference_price,
            options,
        )?;
        self.metrics.authenticated_routed_decisions += 1;
        Ok(DomainAdmission {
            risk_domain: domain,
            admission,
        })
    }

    /// Restore a lane from a `DomainLane::to_state_json` snapshot (restart identity).
    pub fn restore_lane(&mut self, snapshot: &Json) -> Result<RiskDomainId> {
        let state = snapshot
            .get("state")
            .ok_or_else(|| EconError::InvalidJson("missing lane economic state".into()))?;
        let mut core = EconomicCore::from_state_json(state)?;
        let risk_domain = core.config().descriptor.risk_domain.clone();
        // Older lane envelopes may omit redundant routing fields. A present
        // field must agree with the embedded economic image before installation.
        if snapshot.get("risk_domain").is_some_and(|id| id.as_str() != Some(risk_domain.as_str())) {
            return Err(EconError::Conflict { what: "restored lane risk domain mismatch" });
        }
        if let Some(route) = snapshot.get("route") {
            if route != &DomainRoute::of(core.config()).to_json() {
                return Err(EconError::Conflict { what: "restored lane account route mismatch" });
            }
        }
        if let Some(stream) = snapshot.get("journal_stream") {
            let recorded = stream
                .as_str()
                .ok_or_else(|| EconError::InvalidJson("journal stream not a string".into()))?;
            if recorded != journal_stream_id(&risk_domain) {
                return Err(EconError::Conflict {
                    what: "restored lane journal stream mismatch",
                });
            }
        }
        if let Some(identity) = snapshot.get("decision_identity") {
            core.restore_decision_identity_state(identity)?;
        }
        self.install_core_lane(core)
    }

    /// Replace one lane's core (recovery) after verifying the real-account route is unchanged.
    pub fn replace_core(&mut self, domain: &RiskDomainId, mut core: EconomicCore) -> Result<()> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        if &core.config().descriptor.risk_domain != domain {
            return Err(EconError::ModeViolation {
                expected: domain.as_str().to_string(),
                observed: core.config().descriptor.risk_domain.as_str().to_string(),
            });
        }
        if DomainRoute::of(core.config()) != lane.route {
            return Err(EconError::Conflict {
                what: "restored core real-account route differs from installed lane",
            });
        }
        if core.decision_origin_count() == 0 && lane.core.decision_origin_count() > 0 {
            core.merge_decision_identity_state(&lane.core.decision_identity_state_json())?;
        }
        let lane = self.lanes.get_mut(domain).expect("checked lane");
        lane.core = core;
        Ok(())
    }

    pub fn lanes(&self) -> impl Iterator<Item = (&RiskDomainId, &DomainLane)> {
        self.lanes.iter()
    }

    pub fn domains(&self) -> impl Iterator<Item = &RiskDomainId> {
        self.lanes.keys()
    }

    pub fn lane(&self, domain: &RiskDomainId) -> Option<&DomainLane> {
        self.lanes.get(domain)
    }

    pub fn lane_mut(&mut self, domain: &RiskDomainId) -> Option<&mut DomainLane> {
        self.lanes.get_mut(domain)
    }

    pub fn core(&self, domain: &RiskDomainId) -> Option<&EconomicCore> {
        self.lanes.get(domain).map(DomainLane::core)
    }

    pub fn core_mut(&mut self, domain: &RiskDomainId) -> Option<&mut EconomicCore> {
        self.lanes.get_mut(domain).map(DomainLane::core_mut)
    }

    pub fn route_of(&self, domain: &RiskDomainId) -> Option<&DomainRoute> {
        self.lanes.get(domain).map(DomainLane::route)
    }

    pub fn domain_for_route(&self, route: &DomainRoute) -> Option<&RiskDomainId> {
        self.routes.get(route)
    }

    /// Lane that owns an order reference; useful for routing venue reports back.
    pub fn domain_for_client_order(&self, client_order_id: &str) -> Option<&RiskDomainId> {
        self.lanes
            .iter()
            .find(|(_, lane)| lane.core().order_by_client_id(client_order_id).is_some())
            .map(|(domain, _)| domain)
    }

    /// Derive the unique lane for a proposal's domain-bearing actions.
    pub fn auto_domain(&self, proposal: &DecisionProposal) -> Result<RiskDomainId> {
        let mut targets: BTreeSet<RiskDomainId> = BTreeSet::new();
        for action in &proposal.actions {
            match action {
                Action::PlaceIoc {
                    venue,
                    instrument,
                    product,
                    ..
                } | Action::BuyFakBudget { venue, instrument, product, .. }
                | Action::PlaceNative { venue, instrument, product, .. } => {
                    let matches: Vec<&RiskDomainId> = self
                        .lanes
                        .iter()
                        .filter(|(_, lane)| {
                            let descriptor = &lane.core().config().descriptor;
                            &descriptor.venue == venue
                                && lane.core().instrument_base(instrument).is_some()
                                && descriptor.product == *product
                        })
                        .map(|(domain, _)| domain)
                        .collect();
                    match matches.len() {
                        1 => {
                            targets.insert(matches[0].clone());
                        }
                        0 => {
                            return Err(EconError::NotFound {
                                what: "real-account domain route",
                            })
                        }
                        _ => {
                            return Err(EconError::Unsupported(
                                "ambiguous real-account domain route",
                            ))
                        }
                    }
                }
                Action::Cancel {
                    venue,
                    instrument,
                    target,
                } => {
                    let matches: Vec<&RiskDomainId> = self
                        .lanes
                        .iter()
                        .filter(|(_, lane)| {
                            let descriptor = &lane.core().config().descriptor;
                            &descriptor.venue == venue
                                && lane.core().instrument_base(instrument).is_some()
                                && lane.core().order(target).map_or_else(
                                    || lane.core().archived_id_known(*target),
                                    |order| order.strategy == proposal.strategy_instance,
                                )
                        })
                        .map(|(domain, _)| domain)
                        .collect();
                    match matches.len() {
                        1 => {
                            targets.insert(matches[0].clone());
                        }
                        0 => {
                            return Err(EconError::NotFound {
                                what: "real-account domain route",
                            })
                        }
                        _ => {
                            return Err(EconError::Unsupported(
                                "ambiguous real-account domain route",
                            ))
                        }
                    }
                }
                Action::NoOrder => {}
            }
        }
        match targets.len() {
            1 => Ok(targets.into_iter().next().expect("one target")),
            0 => {
                if self.lanes.len() == 1 {
                    Ok(self.lanes.keys().next().expect("one lane").clone())
                } else {
                    Err(EconError::InvalidInput(
                        "cannot infer a risk domain for a decision without a domain-bearing action"
                            .into(),
                    ))
                }
            }
            _ => Err(EconError::Unsupported(
                "cross-domain decision actions are not supported (no distributed transaction)",
            )),
        }
    }

    fn check_proposal_domain(
        &self,
        domain: &RiskDomainId,
        proposal: &DecisionProposal,
    ) -> Result<()> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        let descriptor = &lane.core().config().descriptor;
        for action in &proposal.actions {
            let (venue, instrument) = match action {
                Action::PlaceIoc {
                    venue,
                    instrument,
                    product,
                    ..
                } | Action::BuyFakBudget { venue, instrument, product, .. }
                | Action::PlaceNative { venue, instrument, product, .. } => {
                    if descriptor.product != *product {
                        return Err(EconError::InvalidInput(
                            "decision action product does not belong to this risk domain".into(),
                        ));
                    }
                    (venue, instrument)
                }
                Action::Cancel {
                    venue, instrument, ..
                } => (venue, instrument),
                Action::NoOrder => continue,
            };
            if &descriptor.venue != venue || lane.core().instrument_base(instrument).is_none() {
                return Err(EconError::InvalidInput(
                    "decision action targets a different real-account risk domain".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn cross_domain_intents(
        &self,
        domain: &RiskDomainId,
        proposal: &DecisionProposal,
    ) -> Result<Vec<BehaviorIntent>> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        let mut intents = Vec::new();
        for (index, action) in proposal.actions.iter().enumerate() {
            let (venue,instrument,side)=match action {
                Action::PlaceIoc {venue,instrument,side,..}
                | Action::PlaceNative {venue,instrument,side,..}=>(venue,instrument,side),
                Action::BuyFakBudget {venue,instrument,..}=>(venue,instrument,&Side::Buy),
                _=>continue,
            };
            let order = LogicalOrderId::derive(
                &proposal.decision_key,
                ActionIndex(index as u16),
                venue,
                instrument,
                *side,
            );
            intents.push(BehaviorIntent {
                strategy: proposal.strategy_instance.clone(),
                scope: ScopeId::new(format!("{}-{}", venue.as_str(), instrument.as_str()))?,
                order: Some(order),
                asset: lane
                    .core()
                    .instrument_base(instrument)
                    .ok_or(EconError::NotFound { what: "instrument" })?
                    .clone(),
                side: *side,
                opportunity: Some(proposal.trigger_key.canonical_occurrence_key.clone()),
            });
        }
        Ok(intents)
    }

    /// Canonical admission on an explicit lane. Exactly one lane installs responsibility.
    pub fn admit(
        &mut self,
        domain: &RiskDomainId,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<crate::fixed::Price>,
    ) -> Result<DecisionAdmission> {
        self.admit_with_options(domain, proposal, logical, mono, |_| reference_price, &[],None, &Default::default())
    }

    pub fn admit_perp(
        &mut self,
        domain: &RiskDomainId,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<crate::fixed::Price>,
        options: &[PerpOrderOptions],
    ) -> Result<DecisionAdmission> {
        self.admit_with_options(domain, proposal, logical, mono, |_| reference_price, options,None, &Default::default())
    }

    /// Route from the proposal's own action scope, then admit (single-domain only).
    pub fn admit_auto(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<crate::fixed::Price>,
    ) -> Result<DomainAdmission> {
        let domain = self.auto_domain(proposal)?;
        let admission = self.admit(&domain, proposal, logical, mono, reference_price)?;
        self.metrics.auto_routed_decisions += 1;
        Ok(DomainAdmission {
            risk_domain: domain,
            admission,
        })
    }

    pub fn admit_perp_auto(
        &mut self,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: Option<crate::fixed::Price>,
        options: &[PerpOrderOptions],
    ) -> Result<DomainAdmission> {
        let domain = self.auto_domain(proposal)?;
        let admission =
            self.admit_perp(&domain, proposal, logical, mono, reference_price, options)?;
        self.metrics.auto_routed_decisions += 1;
        Ok(DomainAdmission {
            risk_domain: domain,
            admission,
        })
    }

    fn admit_with_options(
        &mut self,
        domain: &RiskDomainId,
        proposal: &DecisionProposal,
        logical: &LogicalTime,
        mono: &MonoTime,
        reference_price: impl Fn(&InstrumentId) -> Option<crate::fixed::Price>,
        options: &[PerpOrderOptions],
        original_deadline_mono: Option<i64>,
        books: &BTreeMap<InstrumentId, crate::event::MarketCut>,
    ) -> Result<DecisionAdmission> {
        let bound = proposal.bind_perp_options(options)?;
        let proposal = bound.as_ref();
        self.metrics.routed_decisions += 1;
        let admission_start = std::time::Instant::now();
        // Original-cut deadline lateness is measured/reported separately from any
        // engineering contention (the serial owner emits no LOCK_BUSY style disposition).
        if logical.ticks_ns > proposal.cut_ref.original_deadline_ns {
            let late_ns = (logical.ticks_ns - proposal.cut_ref.original_deadline_ns) as u64;
            self.metrics.admission_deadline_late_ns_total = self
                .metrics
                .admission_deadline_late_ns_total
                .saturating_add(late_ns);
            self.metrics.admission_deadline_late_ns_max =
                self.metrics.admission_deadline_late_ns_max.max(late_ns);
        }
        self.check_proposal_domain(domain, proposal)?;
        let intents = self.cross_domain_intents(domain, proposal)?;
        let plan = if self.shared.is_empty() || intents.is_empty() {
            // No configured Parent rule: zero coordination, zero locks, zero messages.
            self.metrics.zero_coordination_decisions += 1;
            None
        } else {
            let wait_start = std::time::Instant::now();
            self.metrics.coordination_checks += 1;
            let prepared = self.shared.prepare(domain, &intents);
            let turn_ns = duration_ns(wait_start.elapsed());
            self.metrics.coordination_turn_ns_total = self
                .metrics
                .coordination_turn_ns_total
                .saturating_add(turn_ns);
            self.metrics.coordination_turn_ns_max =
                self.metrics.coordination_turn_ns_max.max(turn_ns);
            match prepared {
                Ok(plan) if !plan.is_empty() => {
                    let plan_ns = duration_ns(wait_start.elapsed());
                    self.metrics.coordination_wait_ns_total = self
                        .metrics
                        .coordination_wait_ns_total
                        .saturating_add(plan_ns);
                    self.metrics.coordination_wait_ns_max =
                        self.metrics.coordination_wait_ns_max.max(plan_ns);
                    Some(plan)
                }
                Ok(_) => None,
                Err(err) => {
                    self.metrics.coordination_conflicts += 1;
                    self.metrics.coordination_wait_ns_total = self
                        .metrics
                        .coordination_wait_ns_total
                        .saturating_add(turn_ns);
                    self.metrics.coordination_wait_ns_max =
                        self.metrics.coordination_wait_ns_max.max(turn_ns);
                    // Business rejection, installed in the owning lane as a named
                    // disposition. Nothing is reserved and no shared occupancy is added.
                    let lane = self
                        .lanes
                        .get_mut(domain)
                        .ok_or(EconError::NotFound { what: "risk domain" })?;
                    let rejection = lane.core_mut().record_rejection(
                        proposal,
                        "BEHAVIOR_CONFLICT",
                        &err.to_string(),
                        logical,
                        mono,
                    )?;
                    self.record_rejection_code(&rejection.receipt);
                    return Ok(rejection);
                }
            }
        };
        let turn_start = std::time::Instant::now();
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        if !options.is_empty() && !lane.core().is_perp() {
            return Err(EconError::Unsupported("perp admission on a spot domain"));
        }
        let admission = lane.core_mut().admit_with_execution_books(proposal, logical, mono, reference_price, options,original_deadline_mono, books)?;
        let admission_ns = duration_ns(turn_start.elapsed());
        self.metrics.admission_turn_ns_total = self
            .metrics
            .admission_turn_ns_total
            .saturating_add(admission_ns);
        self.metrics.admission_turn_ns_max =
            self.metrics.admission_turn_ns_max.max(admission_ns);
        if let Some(plan) = plan {
            if admission.installed {
                // Single serial shared-owner commit; lanes stay independent, and no
                // cross-ledger transaction is attempted (this decision touched one lane).
                self.shared.commit(&plan);
                self.metrics.cross_domain_turns += 1;
                let total_ns = duration_ns(admission_start.elapsed());
                self.metrics.coordination_turn_ns_total = self
                    .metrics
                    .coordination_turn_ns_total
                    .saturating_add(total_ns);
                self.metrics.coordination_turn_ns_max =
                    self.metrics.coordination_turn_ns_max.max(total_ns);
            }
        }
        self.record_rejection_code(&admission.receipt);
        Ok(admission)
    }

    fn record_rejection_code(&mut self, receipt: &crate::event::DecisionReceipt) {
        if let Some(code) = receipt.disposition.code() {
            *self
                .metrics
                .rejection_codes
                .entry(code.to_string())
                .or_insert(0) += 1;
        }
    }

    /// Record a named business rejection in one lane without installing responsibility.
    pub fn record_rejection(
        &mut self,
        domain: &RiskDomainId,
        proposal: &DecisionProposal,
        code: &str,
        detail: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<DecisionAdmission> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        let admission = lane
            .core_mut()
            .record_rejection(proposal, code, detail, logical, mono)?;
        self.record_rejection_code(&admission.receipt);
        Ok(admission)
    }

    // ------------------------------------------------------------------------------
    // Cross-domain Parent rules (single serial shared owner)
    // ------------------------------------------------------------------------------

    /// Install Parent behavior rules that span several hosted risk domains.
    ///
    /// A rule referencing a domain that is not hosted by this Trading Service is rejected
    /// explicitly: cross-service coordination is not supported (no distributed commit, no
    /// solver). Rules that only span one hosted domain may be installed on screen as well;
    /// the same-domain core coordinator remains the primary path for intra-domain rules.
    pub fn install_cross_domain_rules(&mut self, rules: Vec<CrossDomainRule>) -> Result<()> {
        for rule in &rules {
            if rule.domains.is_empty() {
                return Err(EconError::InvalidInput(
                    "cross-domain rule without risk domains".into(),
                ));
            }
            for domain in &rule.domains {
                if !self.lanes.contains_key(domain) {
                    return Err(EconError::Unsupported("cross-service coordination"));
                }
            }
        }
        self.shared.install_rules(rules)?;
        for (id,lane) in &mut self.lanes {
            let enabled=self.shared.rules().iter().any(|r|r.rule.kind==RuleKind::OpportunityExclusive && r.domains.contains(id));
            lane.core_mut().record_shared_opportunity_origins(enabled);
        }
        Ok(())
    }

    pub fn cross_domain_rules(&self) -> &[CrossDomainRule] {
        self.shared.rules()
    }

    pub fn release_cross_domain_order(&mut self, order: LogicalOrderId) {
        self.shared.release_order(order);
    }

    pub fn release_cross_domain_position(
        &mut self,
        strategy: &StrategyId,
        asset: &AssetId,
        side: Side,
    ) {
        self.shared.release_position(strategy, asset, side);
    }

    pub fn release_cross_domain_opportunity(&mut self, opportunity: &str, strategy: &StrategyId) {
        self.shared.release_opportunity(opportunity, strategy);
    }

    pub fn coordination_report(&self) -> CoordinationReport {
        CoordinationReport {
            configured: !self.shared.is_empty(),
            rules: self.shared.rules().len(),
            occupied_groups: self.shared.occupied_groups(),
            checks: self.metrics.coordination_checks,
            turns: self.metrics.cross_domain_turns,
            conflicts: self.metrics.coordination_conflicts,
            wait_ns_total: self.metrics.coordination_wait_ns_total,
            wait_ns_max: self.metrics.coordination_wait_ns_max,
            turn_ns_total: self.metrics.coordination_turn_ns_total,
            turn_ns_max: self.metrics.coordination_turn_ns_max,
            engineering_retries: self.metrics.engineering_retries,
            rejection_codes: self.metrics.rejection_codes.clone(),
            admission_deadline_late_ns_total: self.metrics.admission_deadline_late_ns_total,
            admission_deadline_late_ns_max: self.metrics.admission_deadline_late_ns_max,
        }
    }

    // ------------------------------------------------------------------------------
    // Lane delegates (each keeps its own sequence/ledger/journal stream)
    // ------------------------------------------------------------------------------

    /// Independent progress snapshot of every lane, keyed by risk domain.
    ///
    /// Lanes share no aggregate sequence: a slow/failed lane never advances or holds
    /// another lane's economic turn.
    pub fn lane_progress(&self) -> BTreeMap<RiskDomainId, LaneProgress> {
        self.lanes
            .iter()
            .map(|(domain, lane)| {
                (
                    domain.clone(),
                    LaneProgress {
                        risk_domain: domain.clone(),
                        domain_id: lane.domain_id().clone(),
                        journal_stream_id: lane.journal_stream_id().to_string(),
                        route: lane.route().clone(),
                        seq: lane.seq(),
                        financial_revision: lane.financial_revision(),
                        stream_epoch: lane.core().stream_epoch(),
                        auth_generation: lane.core().auth_generation(),
                        stopped: lane.core().is_stopped(),
                        pending_events: lane.core().pending_event_count(),
                    },
                )
            })
            .collect()
    }

    /// Owning lane of a venue report (client order identity, then venue order identity).
    pub fn domain_for_report(&self, report: &VenueReport) -> Result<RiskDomainId> {
        for (domain, lane) in &self.lanes {
            let core = lane.core();
            if !Self::report_in_scope(core, report) { continue; }
            if core.order_by_client_id(&report.client_order_id).is_some_and(|o|o.instrument==report.instrument) {
                return Ok(domain.clone());
            }
        }
        Err(EconError::NotFound {
            what: "venue report risk domain",
        })
    }

    fn report_in_scope(core: &EconomicCore, report: &VenueReport) -> bool {
        let descriptor = &core.config().descriptor;
        descriptor.venue == report.venue && descriptor.account == report.account
            && core.instrument_base(&report.instrument).is_some()
    }

    /// Find the account lane and load the one archived order before reading its prior state.
    pub fn resolve_report_domain(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<RiskDomainId> {
        if let Ok(domain) = self.domain_for_report(report) {
            return Ok(domain);
        }
        let digest = report.report_digest();
        let mut candidates = self.lanes.iter().filter(|(_, lane)| {
            let core = lane.core();
            Self::report_in_scope(core, report) && core.archived_client_possible(&report.client_order_id)
        });
        let Some((domain, lane)) = candidates.next() else {
            return Err(EconError::NotFound { what: "venue report risk domain" });
        };
        if candidates.next().is_some() {
            return Err(EconError::Conflict { what: "archived report risk domain is ambiguous" });
        }
        let domain = domain.clone();
        if lane.core().report_already_installed(&digest) { return Ok(domain); }
        let core = self.core_mut(&domain).expect("selected risk domain");
        core.validate_report_scope(report)?;
        core.ensure_historical_client(&report.client_order_id, logical, mono)?;
        if core.order_by_client_id(&report.client_order_id)
            .is_none_or(|order| order.instrument != report.instrument) {
            return Err(EconError::Conflict { what: "archived client order does not match report instrument" });
        }
        Ok(domain)
    }

    /// Route one venue report to its owning lane and apply it there.
    pub fn route_report(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<RiskDomainId> {
        let domain = self.resolve_report_domain(report, logical, mono)?;
        self.apply_report(&domain, report, logical, mono)?;
        Ok(domain)
    }

    /// Owning lane of an actual-writer transport fact.
    pub fn domain_for_transport_fact(
        &self,
        fact: &crate::event::TransportFact,
    ) -> Result<RiskDomainId> {
        for (domain, lane) in &self.lanes {
            if lane.core().order(&fact.logical_order_id).is_some() {
                return Ok(domain.clone());
            }
        }
        let mut candidates = self.lanes.iter().filter(|(_, lane)| {
            lane.core().archived_id_known(fact.logical_order_id)
        });
        let (domain, _) = candidates.next().ok_or(EconError::NotFound { what: "transport fact risk domain" })?;
        if candidates.next().is_some() {
            return Err(EconError::Conflict { what: "archived transport risk domain is ambiguous" });
        }
        Ok(domain.clone())
    }

    /// Route one actual-writer transport fact to its owning lane and install it there.
    pub fn route_transport_fact(
        &mut self,
        fact: &crate::event::TransportFact,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<RiskDomainId> {
        let domain = self.domain_for_transport_fact(fact)?;
        self.install_transport_fact(&domain, fact, logical, mono)?;
        Ok(domain)
    }

    fn observe_order_position(&mut self,domain:&RiskDomainId,id:LogicalOrderId) {
        if self.shared.is_empty() {return;}
        if let Some((intent,held))=self.lanes.get(domain).and_then(|lane|lane.core().order_behavior_claim(id)) {self.shared.observe_order(domain,&intent,held);}
        if let Some(claims)=self.lanes.get(domain).and_then(|lane|lane.core().order_position_claims(id)) {self.shared.observe_positions(domain,&claims);}
    }

    /// I04 disposition scoped to one lane: install a proof-based locally-not-sent
    /// disposition and release the shared cross-domain occupancy of that order exactly
    /// once, keeping the lane ledger authoritative.
    pub fn install_local_not_sent(
        &mut self,
        domain: &RiskDomainId,
        order_id: &LogicalOrderId,
        reason: LocalNotSentReason,
        evidence: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<LocalNotSentReceipt> {
        let receipt = {
            let lane = self
                .lanes
                .get_mut(domain)
                .ok_or(EconError::NotFound { what: "risk domain" })?;
            lane.core_mut()
                .install_local_not_sent(order_id, reason, evidence, logical, mono)?
        };
        self.observe_order_position(domain,*order_id);
        if receipt.released.is_positive() {
            self.shared.release_order(*order_id);
        }
        Ok(receipt)
    }

    /// I04 disposition scoped to one lane: hold the unknown-delivery obligation without
    /// releasing anything and without touching any other lane.
    pub fn hold_unknown_obligation(
        &mut self,
        domain: &RiskDomainId,
        order_id: &LogicalOrderId,
        reason: AmbiguousDeliveryReason,
        evidence: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<UnknownObligationHeld> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut()
            .hold_unknown_obligation(order_id, reason, evidence, logical, mono)
    }

    /// Accepted-but-unclaimed orders of one lane (restart classification source).
    pub fn unsubmitted_orders(
        &self,
        domain: &RiskDomainId,
    ) -> Result<Vec<UnsubmittedOrderView>> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        Ok(lane.core().unsubmitted_orders())
    }

    pub fn apply_report(
        &mut self,
        domain: &RiskDomainId,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        self.install_report(domain, report, |core| core.apply_report(report, logical, mono))
    }

    pub fn apply_split_paper_buy(
        &mut self,
        domain: &RiskDomainId,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        self.install_report(domain, report, |core| {
            core.stage_split_paper_buy(report, logical, mono).map(|_| ())
        })
    }

    #[cfg(feature = "paper-fee-fixtures")]
    pub fn apply_paper_buy_awaiting_fee(
        &mut self,
        domain: &RiskDomainId,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        self.install_report(domain, report, |core| {
            core.apply_paper_buy_awaiting_fee(report, logical, mono).map(|_| ())
        })
    }

    fn install_report(
        &mut self,
        domain: &RiskDomainId,
        report: &VenueReport,
        apply: impl FnOnce(&mut EconomicCore) -> Result<()>,
    ) -> Result<()> {
        let lane = self.lanes.get_mut(domain).ok_or(EconError::NotFound { what: "risk domain" })?;
        let start = lane.core().pending_event_count();
        let result = apply(lane.core_mut());
        if self.shared.is_empty() {
            return result;
        }
        // A failed call can leave FILL_PENDING on the reported order or commit
        // earlier fills before a subsequent pending settlement fails.
        let reported = lane.core().order_by_client_id(&report.client_order_id).map(|order| order.id);
        let additional = additional_fill_orders(lane.core().pending_events_since(start), reported);
        for id in reported.into_iter().chain(additional) {
            self.observe_order_position(domain, id);
        }
        result
    }

    pub fn install_transport_fact(
        &mut self,
        domain: &RiskDomainId,
        fact: &crate::event::TransportFact,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let released_order = {
            let lane = self
                .lanes
                .get_mut(domain)
                .ok_or(EconError::NotFound { what: "risk domain" })?;
            lane.core_mut().install_transport_fact(fact, logical, mono)?;
            lane.core()
                .order(&fact.logical_order_id)
                .filter(|order| order.state == crate::oms::OrderState::ProvenNotSent)
                .map(|order| order.id)
        };
        self.observe_order_position(domain,fact.logical_order_id);
        if let Some(order) = released_order {
            self.shared.release_order(order);
        }
        Ok(())
    }

    pub fn drain_domain_events(&mut self, domain: &RiskDomainId) -> Result<Vec<DomainEvent>> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        Ok(lane.core_mut().drain_events())
    }

    /// Drain every lane into its own Journal stream. Streams are never merged.
    pub fn drain_events(&mut self) -> Vec<DomainEventBatch> {
        let mut batches = Vec::new();
        for (risk_domain, lane) in &mut self.lanes {
            let events = lane.core_mut().drain_events();
            if events.is_empty() {
                continue;
            }
            batches.push(DomainEventBatch {
                risk_domain: risk_domain.clone(),
                journal_stream_id: lane.journal_stream_id().to_string(),
                events,
            });
        }
        batches
    }

    pub fn stop(
        &mut self,
        domain: &RiskDomainId,
        reason: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<u64> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().stop(reason, logical, mono)
    }

    pub fn stop_all(
        &mut self,
        reason: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Vec<(RiskDomainId, u64)>> {
        let domains: Vec<RiskDomainId> = self.lanes.keys().cloned().collect();
        let mut stopped = Vec::new();
        for domain in domains {
            let sequence = self.stop(&domain, reason, logical, mono)?;
            stopped.push((domain, sequence));
        }
        Ok(stopped)
    }

    pub fn clear_stop(&mut self, domain: &RiskDomainId) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().clear_stop();
        Ok(())
    }

    pub fn set_auth_generation(&mut self, domain: &RiskDomainId, generation: u64) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().set_auth_generation(generation);
        Ok(())
    }

    pub fn auth_generation(&self, domain: &RiskDomainId) -> Result<u64> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        Ok(lane.core().auth_generation())
    }

    /// Adopt a durable stream epoch for one lane (new segment, explicit gap).
    pub fn set_stream_epoch(&mut self, domain: &RiskDomainId, epoch: u64) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().set_stream_epoch(epoch);
        Ok(())
    }

    pub fn is_stopped(&self, domain: &RiskDomainId) -> Result<bool> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        Ok(lane.core().is_stopped())
    }

    pub fn stop_reason(&self, domain: &RiskDomainId) -> Result<Option<String>> {
        let lane = self
            .lanes
            .get(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        Ok(lane.core().stop_reason().map(|reason| reason.to_string()))
    }

    pub fn install_balance(
        &mut self,
        domain: &RiskDomainId,
        asset: &AssetId,
        amount: Cash,
    ) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().install_balance(asset, amount)
    }

    pub fn allocate(
        &mut self,
        domain: &RiskDomainId,
        strategy: &StrategyId,
        asset: &AssetId,
        amount: Cash,
    ) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().allocate(strategy, asset, amount)
    }

    pub fn allocate_inventory(
        &mut self,
        domain: &RiskDomainId,
        strategy: &StrategyId,
        asset: &AssetId,
        qty: Cash,
        cost: Cash,
    ) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut()
            .allocate_inventory(strategy, asset, qty, cost)
    }

    pub fn install_rules(
        &mut self,
        domain: &RiskDomainId,
        rules: Vec<BehaviorRule>,
    ) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().install_rules(rules)
    }

    pub fn set_perp_margin_params(
        &mut self,
        domain: &RiskDomainId,
        params: PerpMarginParams,
    ) -> Result<()> {
        let lane = self
            .lanes
            .get_mut(domain)
            .ok_or(EconError::NotFound { what: "risk domain" })?;
        lane.core_mut().set_perp_margin_params(params)
    }

    pub fn metrics(&self) -> MultiDomainMetrics {
        let mut metrics = self.metrics.clone();
        metrics.domains = self.lanes.len();
        metrics
    }

    pub fn lane_metrics(&self) -> BTreeMap<RiskDomainId, crate::core::CoreMetrics> {
        self.lanes
            .iter()
            .map(|(domain, lane)| (domain.clone(), lane.core().metrics()))
            .collect()
    }

    // ------------------------------------------------------------------------------
    // Additive multi-domain snapshot (routing + shared behavior + per-lane state)
    // ------------------------------------------------------------------------------

    pub fn to_state_json(&self) -> Json {
        let lanes = self
            .lanes
            .values()
            .map(DomainLane::to_state_json)
            .collect::<Vec<_>>();
        let authorizations = self
            .authorizations
            .iter()
            .map(|(domain, entry)| {
                Json::object()
                    .set("risk_domain", Json::str(domain.as_str()))
                    .set(
                        "strategies",
                        Json::array(
                            entry
                                .values()
                                .map(StrategyDomainAuthorization::to_json)
                                .collect(),
                        ),
                    )
            })
            .collect::<Vec<_>>();
        Json::object()
            .set("schema", Json::str(MULTIDOMAIN_SCHEMA))
            .set("service_id", Json::str(self.service_id.clone()))
            .set("timeline", Json::str(self.timeline.as_str()))
            .set("lanes", Json::array(lanes))
            .set("authorizations", Json::array(authorizations))
            .set("shared_behavior", self.shared.to_state_json())
    }

    pub fn from_state_json(value: &Json) -> Result<MultiDomain> {
        if value.str_field("schema")? != MULTIDOMAIN_SCHEMA {
            return Err(EconError::Unsupported("multi-domain state schema"));
        }
        let timeline = TimelineId::new(value.str_field("timeline")?)?;
        let mut domain = MultiDomain::new(value.str_field("service_id")?, timeline)?;
        for lane in value
            .get("lanes")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing lanes".into()))?
        {
            domain.restore_lane(lane)?;
        }
        for entry in value
            .get("authorizations")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            let risk_domain = RiskDomainId::new(entry.str_field("risk_domain")?)?;
            if !domain.lanes.contains_key(&risk_domain) {
                return Err(EconError::Conflict {
                    what: "restored authorization references an unhosted risk domain",
                });
            }
            let strategies = entry.get("strategies").and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing authorization strategies".into()))?;
            // Keep the economic books of an old unapproved shared margin account
            // available for reports/reconciliation without reinstalling its grants.
            let core = domain.core(&risk_domain).expect("validated lane");
            if core.is_perp() && core.perp_books().is_empty() && (strategies.len() > 1 || core.ledger().strategies().count() > 1) {
                continue;
            }
            for authorization in strategies {
                domain.install_strategy_authorization(
                    &risk_domain,
                    StrategyDomainAuthorization::from_json(authorization)?,
                )?;
            }
        }
        if let Some(shared) = value.get("shared_behavior") {
            domain.shared = SharedBehaviorOwner::from_state_json(shared)?;
            for (id,lane) in &mut domain.lanes {
                let enabled=domain.shared.rules().iter().any(|r|r.rule.kind==RuleKind::OpportunityExclusive && r.domains.contains(id));
                lane.core_mut().record_shared_opportunity_origins(enabled);
            }
        }
        Ok(domain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{Digest, LogicalRunId};

    #[test]
    fn one_report_refreshes_each_additional_fill_owner_once() {
        let id = |byte| LogicalOrderId(Digest::from_bytes([byte; 32]));
        let event = |seq, kind, owner| DomainEvent::issue(
            RiskDomainId::new("spot").unwrap(), 1, seq, kind, Json::object(), Some(owner),
            None, None, None, LogicalRunId::new("test").unwrap(), 1, seq, vec![],
            LogicalTime::new(TimelineId::new("test").unwrap(), 1), MonoTime::new("test", 1), "test",
        );
        let events = [
            event(1, DomainEventType::FillApplied, id(1)),
            event(2, DomainEventType::FillApplied, id(2)),
            event(3, DomainEventType::FillApplied, id(2)),
            event(4, DomainEventType::FillApplied, id(3)),
            event(5, DomainEventType::RecoveryObserved, id(4)),
        ];
        assert!(additional_fill_orders(&events[..1], Some(id(1))).is_empty());
        assert_eq!(additional_fill_orders(&events, Some(id(1))), BTreeSet::from([id(2), id(3)]));
        assert_eq!(additional_fill_orders(&events[..2], None), BTreeSet::from([id(1), id(2)]));
    }
}
