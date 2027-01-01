//! Verify the independently retained private-desk prefix. This is a cash
//! projection only. No command is submitted and no executable state is installed.
use super::*;
use crate::capital::{
    principal_json, CapitalAccountLiability, CapitalAction, CapitalAllocation, CapitalCommand,
    CapitalContract, CapitalGrant, CapitalPrincipalSources, CapitalReceipt, DESK,
};
use crate::strategy::{Program, StrategyManifest};

fn sealed(doc: &Json) -> Result<&Json> {
    doc.config_fields("Spot proof", &["pin", "body"])?;
    let body = checked(doc)?;
    if doc.str_field("pin")? != Digest::of_json(body).hex() {
        return Err(invalid());
    }
    Ok(body)
}

struct Link {
    pin: Digest,
    event: DomainEvent,
    command: CapitalCommand,
    ms: u64,
}

fn chain(funding: &Json, scope: &Json) -> Result<Vec<Link>> {
    let links = array(funding, "links")?;
    if !(3..=MAX_ROWS).contains(&links.len()) {
        return Err(invalid());
    }
    let mut out: Vec<Link> = Vec::with_capacity(links.len());
    let mut commands = BTreeSet::new();
    let mut previous = Digest::ZERO;
    for link in links {
        let body = sealed(link)?;
        body.config_fields(
            "Spot capital link",
            &["schema", "previous", "event", "receipt"],
        )?;
        let raw = field(body, "event")?;
        let event = DomainEvent::from_json(raw)?;
        let p = &event.payload;
        let ms = p.uint_field::<u64>("authority_time_ms")?;
        let cmd = field(p, "command")?;
        let command = CapitalCommand::from_json(cmd)?;
        let receipt = CapitalReceipt {
            command_id: command.command_id.clone(),
            command_digest: Digest::of_json(cmd),
            epoch: event.stream_epoch,
            sequence: event.sequence,
            event_id: event.event_id,
            effect: field(p, "effect")?.clone(),
        };
        if body.str_field("schema")? != "myrmeon-spot-capital-link/1"
            || body.str_field("previous")? != previous.hex()
            || event.to_json() != *raw
            || event.payload_digest != Digest::of_json(p)
            || event.event_type != DomainEventType::CapitalManagementInstalled
            || event.provenance != "economic-core"
            || event.stream_epoch != 1
            || raw.int_field("sequence")? <= 0
            || raw.int_field("financial_revision")? <= 0
            || raw.int_field("auth_generation")? <= 0
            || event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.strategy_instance.is_some()
            || !event.causal_refs.is_empty()
            || event.domain_id.as_str() != scope.str_field("risk_domain")?
            || event.logical_run.as_str() != scope.str_field("run")?
            || event.logical_time.timeline_id.as_str() != scope.str_field("timeline")?
            || event.mono_time.boot_namespace.is_empty()
            || event.mono_time.ticks_ns < 0
            || ms == 0
            || command.reviewed_replacement_digest.is_some()
            || command.to_json() != *cmd
            || !commands.insert(command.command_id.clone())
            || receipt.to_json() != *field(body, "receipt")?
        {
            return Err(invalid());
        }
        // Other Journal events may intervene. Capital links themselves must
        // form a single increasing history from this writer and clock.
        if let Some(last) = out.last() {
            let prior = &last.event;
            if event.sequence <= prior.sequence
                || event.financial_revision <= prior.financial_revision
                || event.auth_generation != prior.auth_generation
                || event.mono_time.boot_namespace != prior.mono_time.boot_namespace
                || event.mono_time.ticks_ns < prior.mono_time.ticks_ns
                || event.logical_time.ticks_ns < prior.logical_time.ticks_ns
                || ms < last.ms
            {
                return Err(invalid());
            }
        }
        previous = digest(link, "pin")?;
        out.push(Link {
            pin: previous,
            event,
            command,
            ms,
        });
    }
    if funding.str_field("head")? != previous.hex() {
        return Err(invalid());
    }
    Ok(out)
}

struct Activation<'a> {
    index: usize,
    contract: &'a CapitalContract,
    owner: Json,
}

fn verify_contract(
    contract: &CapitalContract,
    grant: &CapitalGrant,
    ms: u64,
) -> Result<InstrumentId> {
    contract.check_execution_scope(Mode::LiveControlled)?;
    contract.desk_order_cap()?;
    let def = &contract.definition;
    // This historical cash-only archive has no per-order shared_sources.
    // A zero-principal account contract needs its original Journal postings.
    def.config_fields(
        "controlled desk contract",
        &["instrument", "manifest", "program", "desk_limits_v2", "restart_policy_v1", "shared_quote_v1"],
    )?;
    let instrument = InstrumentId::new(def.str_field("instrument")?)?;
    let manifest = StrategyManifest::from_json(field(def, "manifest")?)?;
    let program = field(def, "program")?;
    manifest.check_service_eligibility()?;
    Program::from_json(program)?.verify(&manifest)?;
    if contract.generation != 1
        || contract.kind != CapitalContractKind::Continuous
        || contract.execution_id.is_some()
        || contract.expires_at_ms <= ms
        || grant
            .expires_at_ms
            .is_some_and(|end| contract.expires_at_ms > end)
        || !grant.instruments.contains(&instrument)
        || manifest.strategy_id != contract.strategy
        || !manifest
            .mode_compat
            .iter()
            .any(|m| m == Mode::LiveControlled.as_str())
        || manifest.digest() != contract.manifest_digest
        || Digest::of_json(program) != contract.program_digest
    {
        return Err(invalid());
    }
    Ok(instrument)
}

// Only the early desk bid reduces free cash in the final allocation
// receipt. A second, independently retained desk bid can use only the
// remainder after that allocation and the first reservation.
#[derive(Clone, Copy)]
struct DeskHolds {
    at_allocation: Cash,
    after_allocation: Cash,
}

impl DeskHolds {
    fn validate(self, desk_cash: Cash) -> Result<Cash> {
        if self.at_allocation.checked_add(self.after_allocation)? > desk_cash {
            return Err(invalid());
        }
        Ok(self.at_allocation)
    }
}

fn manual_hold(row: &Json, owner: &Json, ack: &VenueReport) -> Result<Cash> {
    let request = field(owner, "request")?;
    let terms = field(request, "order")?;
    let spec = field(terms, "market_spec")?;
    let rate = Bps::new(terms.int_field("fee_upper_bps")?)?;
    if owner.str_field("kind")? != "PERSONAL"
        || request.str_field("origin")? != "PERSONAL"
        || request.str_field("book")? != "personal"
        || terms.str_field("venue")? != ack.venue.as_str()
        || terms.str_field("product")? != "SPOT"
        || spec.str_field("quote")? != ack.fee_asset.as_str()
        || rate.0 != 10
        || spec.int_field("fee_upper_bps")? != rate.0
    {
        return Err(invalid());
    }
    let principal = ack.price.mul_qty_ceil(amount(row, "quantity")?.to_qty()?)?;
    // Original limit orders cap notional before fees. A request without
    // a ticket cap inherited its separate account limits.
    if let Some(cap) = terms.config_str("max_order")? {
        if principal > Cash::parse(cap)? {
            return Err(invalid());
        }
    }
    principal.checked_add(principal.fee_ceil(rate)?)
}

// Classify by the admission head and revision, never by receipt delivery
// order. The three earlier owners are required even if a later bid exists.
fn late_desk_holds(links: &[Link], claims: &[Json]) -> Result<Option<DeskHolds>> {
    let last = links.last().ok_or_else(invalid)?;
    if !matches!(last.command.action, CapitalAction::Allocate { .. }) {
        return Ok(None);
    }
    if links.len() != 6
        || !matches!(claims.len(), 3 | 4)
        || !links[1..3]
            .iter()
            .all(|l| matches!(l.command.action, CapitalAction::Allocate { .. }))
        || !links[3..5]
            .iter()
            .all(|l| matches!(l.command.action, CapitalAction::ActivateContract { .. }))
    {
        return Err(invalid());
    }
    let mut early = BTreeSet::new();
    let mut first = None;
    let mut later = None;
    for claim in claims {
        let row = sealed(claim)?;
        let owner = field(row, "owner")?;
        let name = owner.str_field("book")?;
        let ack = VenueReport::from_json(field(row, "ack")?)?;
        let acknowledged = u64::try_from(ack.time.ticks_ns).map_err(|_| invalid())? / 1_000_000;
        let revision = row.uint_field::<u64>("admission_revision")?;
        if row.str_field("side")? != "BUY" {
            return Err(invalid());
        }
        if row.str_field("capital_head")? == last.pin.hex() {
            if name != DESK
                || later.is_some()
                || revision <= last.event.financial_revision
                || acknowledged <= last.ms
            {
                return Err(invalid());
            }
            later = Some(manual_hold(row, owner, &ack)?);
        } else {
            if !early.insert(name)
                || revision >= last.event.financial_revision
                || acknowledged >= last.ms
            {
                return Err(invalid());
            }
            if name == DESK {
                first = Some(manual_hold(row, owner, &ack)?);
            }
        }
    }
    if early.len() != 3 {
        return Err(invalid());
    }
    Ok(Some(DeskHolds {
        at_allocation: first.ok_or_else(invalid)?,
        after_allocation: later.unwrap_or(Cash::ZERO),
    }))
}

fn with_desk(cash: Json, remainder: Cash) -> Json {
    cash.set(
        DESK,
        Json::object()
            .set("cash", money(remainder))
            .set("personal", Json::Bool(true)),
    )
}

// A final revocation closes the admission interval. Its receipt is part of
// the capital projection but its head can never authorize an earlier order.
// Only the fully witnessed four-bid history has a measured revoked form.
fn admission_links<'a>(
    links: &'a [Link],
    claims: &[Json],
) -> Result<(&'a [Link], Option<&'a Link>)> {
    let (last, earlier) = links.split_last().ok_or_else(invalid)?;
    if !matches!(last.command.action, CapitalAction::Revoke(_)) {
        return Ok((links, None));
    }
    if earlier.len() != 6
        || claims.len() != 4
        || !matches!(earlier[5].command.action, CapitalAction::Allocate { .. })
    {
        return Err(invalid());
    }
    for claim in claims {
        let row = sealed(claim)?;
        let time = field(field(row, "ack")?, "time")?.uint_field::<u64>("ticks_ns")?;
        if row.uint_field::<u64>("admission_revision")? >= last.event.financial_revision
            || time / 1_000_000 >= last.ms
        {
            return Err(invalid());
        }
    }
    Ok((earlier, Some(last)))
}

fn project<'a>(
    links: &'a [Link],
    revocation: Option<&'a Link>,
    opening: &Json,
    grant: &CapitalGrant,
    late_hold: Option<DeskHolds>,
) -> Result<(Json, BTreeMap<String, Activation<'a>>, usize)> {
    let desk = grant.desk_source.as_ref().ok_or_else(invalid)?;
    let total = amount(opening, "total")?;
    grant.validate_new_principal_limits(total)?;
    grant.validate_new_turnover_limits()?;
    if !total.is_positive()
        || grant.principal != "private-operator"
        || !desk.matches_account(
            Mode::LiveControlled,
            "binance",
            Product::Spot,
            "synthetic",
            "USDT",
        )
        || grant.account_liability != CapitalAccountLiability::AllocatedCapital
        || grant.grant.generation != 1
        || grant.credential_binding == Digest::ZERO
        || grant.instruments.is_empty()
        || grant.revoked
    {
        return Err(invalid());
    }
    let mut cash = Json::object();
    let mut committed = Cash::ZERO;
    let mut tasks = BTreeMap::<String, Cash>::new();
    let mut allocations = BTreeMap::new();
    let mut strategies = BTreeSet::new();
    let mut contracts = BTreeSet::new();
    let mut active = BTreeMap::new();
    let mut cut = 0;
    for (i, link) in links.iter().chain(revocation).enumerate() {
        if link.command.grant_ref() != &grant.grant || !grant.contains_time(link.ms) {
            return Err(invalid());
        }
        let mut schema = "myrmeon-capital-management/6";
        let mut effect = Json::object().set("source_book", Json::str(DESK));
        let mut credits = Vec::new();
        let mut flows = Json::object();
        let mut affected = Vec::new();
        let allocation = match &link.command.action {
            CapitalAction::Authorize(_) if i == 0 => {
                schema = if grant.has_disabled_limit() {
                    "myrmeon-capital-authorization/2"
                } else {
                    "myrmeon-capital-authorization/1"
                };
                let revision = link.event.financial_revision as i64;
                effect = effect
                    .set("financial_revision_before", Json::int(revision - 1))
                    .set("financial_revision_after", Json::int(revision));
                None
            }
            // Revocation posts no principal, credits, allocation or flow.
            // Recompute its exact management receipt below. Keep the earlier
            // activation only for historical attribution of its old fills.
            CapitalAction::Revoke(_) if i == links.len() => None,
            CapitalAction::Allocate {
                task_id,
                allocation: a,
                ..
            } if active.is_empty() || late_hold.is_some() && i + 1 == links.len() => {
                let desk_hold = if active.is_empty() {
                    cut = i;
                    None
                } else {
                    // Check the historical opening before touching the new book.
                    // The active claims still refer to pre-draw link heads.
                    if active.len() != 2
                        || a.strategy.as_str() == DESK
                        || a.allow_additional_principal
                        || field(opening, "books")?
                            != &with_desk(cash.clone(), total.checked_sub(committed)?)
                    {
                        return Err(invalid());
                    }
                    late_hold
                };
                let task = grant.task_limits.get(task_id).ok_or_else(invalid)?;
                let used = tasks.entry(task_id.clone()).or_default();
                if !a.amount.is_positive()
                    || a.pending_symbol.is_some()
                    || !desk.allows(task_id, &a.strategy)
                    || !strategies.insert(a.strategy.clone())
                    || allocations.contains_key(&a.allocation_id)
                    || used.is_positive()
                        && (!task.allow_additional_principal
                            || !desk.rotation_tasks.contains(task_id))
                {
                    return Err(invalid());
                }
                *used = used.checked_add(a.amount)?;
                committed = committed.checked_add(a.amount)?;
                if *used > task.max_principal || committed > total {
                    return Err(invalid());
                }
                let desk_hold = match desk_hold {
                    Some(holds) => holds.validate(total.checked_sub(committed)?)?,
                    None => Cash::ZERO,
                };
                cash = cash.set(
                    a.strategy.as_str(),
                    Json::object().set("cash", money(a.amount)),
                );
                credits.push(
                    Json::object()
                        .set("book", Json::str(a.strategy.as_str()))
                        .set("amount", money(a.amount)),
                );
                effect = effect
                    .set("task_id", Json::str(task_id))
                    .set("task_committed", money(*used))
                    .set("committed_principal", money(committed))
                    .set(
                        "desk_free_after_ack",
                        money(total.checked_sub(committed)?.checked_sub(desk_hold)?),
                    );
                Some(
                    allocations
                        .entry(a.allocation_id.clone())
                        .or_insert(CapitalAllocation {
                            strategy: a.strategy.clone(),
                            task_id: task_id.clone(),
                            allocation_id: a.allocation_id.clone(),
                            principal: a.amount,
                            allow_additional_principal: a.allow_additional_principal
                                && task.allow_additional_principal,
                            principal_sources: CapitalPrincipalSources {
                                initial: a.amount,
                                ..Default::default()
                            },
                            revolving: Some(Default::default()),
                            bound_instrument: None,
                            unattributed_cost_cut: 0,
                        }),
                )
            }
            CapitalAction::ActivateContract { contract: c, .. } if cut > 0 => {
                let a = allocations.get_mut(&c.allocation_id).ok_or_else(invalid)?;
                if a.strategy != c.strategy
                    || a.bound_instrument.is_some()
                    || !contracts.insert(&c.contract_id)
                {
                    return Err(invalid());
                }
                a.bound_instrument = Some(verify_contract(c, grant, link.ms)?);
                let owner = CapitalOrderOwnership {
                    grant: grant.grant.clone(),
                    strategy: a.strategy.clone(),
                    allocation_id: a.allocation_id.clone(),
                    contract_id: c.contract_id.clone(),
                    generation: c.generation,
                    execution_id: None,
                }
                .to_json();
                active.insert(
                    a.strategy.as_str().to_owned(),
                    Activation {
                        index: i,
                        contract: c,
                        owner,
                    },
                );
                effect = effect
                    .set("contract_id", Json::str(&c.contract_id))
                    .set("contract_generation", Json::int(1))
                    .set("execution_id", Json::Null);
                Some(a)
            }
            _ => return Err(invalid()),
        };
        if let Some(a) = allocation {
            flows = flows.set(a.strategy.as_str(), money(a.principal));
            affected.push(a.to_json());
        }
        if grant.principal_limit.is_some_and(|limit| committed > limit) {
            return Err(invalid());
        }
        let remaining = grant
            .principal_limit
            .map(|limit| limit.checked_sub(committed))
            .transpose()?;
        effect = effect
            .set("credits", Json::array(credits))
            .set("net_inflow_by_strategy", flows)
            .set("affected_allocations", Json::array(affected))
            .set("remaining_principal", principal_json(remaining));
        let payload = Json::object()
            .set("schema", Json::str(schema))
            .set("account", Json::str("synthetic"))
            .set("venue", Json::str("binance"))
            .set("product", Json::str("SPOT"))
            .set("settlement_asset", Json::str("USDT"))
            .set("authority_time_ms", Json::int(link.ms as i64))
            .set("command", link.command.to_json())
            .set("effect", effect);
        if payload != link.event.payload {
            return Err(invalid());
        }
    }
    cash = with_desk(cash, total.checked_sub(committed)?);
    if cut == 0
        // A retained prefix can end before another funded strategy activates.
        // Keep its opening cash, without granting it an owner or a claim.
        || active.is_empty()
        || opening.str_field("capital_head")? != links[cut].pin.hex()
        || late_hold.is_none() && field(opening, "books")? != &cash
        || field(opening, "total")? != &money(total)
    {
        return Err(invalid());
    }
    for (name, activation) in &active {
        let a = &allocations[&activation.contract.allocation_id];
        let row = field(&cash, name)?
            .clone()
            .set("owner", activation.owner.clone())
            .set("task_id", Json::str(&a.task_id));
        cash = cash.set(name, row);
    }
    Ok((cash, active, cut))
}

// A receipt for this strategy must identify the actual admitted action.
// A single action has index zero, including when another book bid identically.
fn verify_decision(
    row: &Json,
    owner: &Json,
    contract: &CapitalContract,
    ack: &VenueReport,
    logical: LogicalOrderId,
) -> Result<()> {
    let raw = field(owner, "proposal")?;
    let proposal = DecisionProposal::from_json(raw)?;
    let key = &proposal.decision_key;
    let trigger = &proposal.trigger_key;
    let [Action::PlaceNative {
        venue,
        instrument,
        product: Product::Spot,
        side,
        price,
        qty,
        total_pusd: None,
        reduce_only: false,
        native_order,
    }] = proposal.actions.as_slice()
    else {
        return Err(invalid());
    };
    let (payload, encoded) = proposal.encoded_with_digest();
    if encoded != *raw
        || owner.str_field("proposal_digest")? != payload.hex()
        || owner.str_field("decision")? != key.as_string()
        || proposal.strategy_instance != contract.strategy
        || key.strategy_id != contract.strategy
        || key.strategy_version
            != field(&contract.definition, "manifest")?.str_field("strategy_version")?
        || key.trigger_digest != trigger.digest()
        || key.predecessor_revision != proposal.predecessor_revision
        || trigger.mode != Mode::LiveControlled
        || trigger.logical_run != proposal.logical_run
        || proposal.logical_run.as_str() != field(row, "scope")?.str_field("run")?
        || proposal.auth_generation != row.uint_field::<u64>("generation")?
        || !proposal.perp_options.is_empty()
        || venue != &ack.venue
        || instrument != &ack.instrument
        || side.as_str() != row.str_field("side")?
        || *price != ack.price
        || Cash::from(*qty) != amount(row, "quantity")?
        || native_order.to_json()
            != Json::object()
                .set("order_type", Json::str("LIMIT"))
                .set("time_in_force", Json::str("GTC"))
        || LogicalOrderId::derive(key, ActionIndex(0), venue, instrument, *side) != logical
    {
        return Err(invalid());
    }
    Ok(())
}

fn verify_claims(
    claims: &[Json],
    links: &[Link],
    cut: usize,
    scope: &Json,
    books: &Json,
    active: &BTreeMap<String, Activation<'_>>,
) -> Result<()> {
    let heads: BTreeMap<_, _> = links
        .iter()
        .enumerate()
        .skip(cut)
        .map(|(i, l)| (l.pin.hex(), i))
        .collect();
    let mut native = BTreeSet::new();
    let mut clients = BTreeSet::new();
    let mut orders = BTreeSet::new();
    // An activation authorizes a strategy but cannot prove a placement.
    // A lost response leaves that native order external, even if the
    // corresponding activation is present in the retained prefix.
    let mut requests = BTreeSet::new();
    for claim in claims {
        let row = sealed(claim)?;
        row.config_fields(
            "Spot origin",
            &[
                "schema",
                "scope",
                "owner",
                "logical_order",
                "attempt",
                "generation",
                "side",
                "quantity",
                "ack",
                "capital_head",
                "admission_revision",
            ],
        )?;
        let i = *heads
            .get(row.str_field("capital_head")?)
            .ok_or_else(invalid)?;
        let ack = VenueReport::from_json(field(row, "ack")?)?;
        let logical = LogicalOrderId(digest(row, "logical_order")?);
        let generation = row.uint_field::<u64>("generation")?;
        let admission_revision = row.uint_field::<u64>("admission_revision")?;
        let ms = u64::try_from(ack.time.ticks_ns).map_err(|_| invalid())? / 1_000_000;
        if row.str_field("schema")? != "myrmeon-spot-origin/1"
            || field(row, "scope")? != scope
            || ack.to_json() != *field(row, "ack")?
            || ack.provenance != crate::oms::CONTROLLED_SPOT_PLACEMENT
            || ack.kind != VenueReportKind::Accepted
            || ack.venue.as_str() != "binance"
            || ack.account.as_str() != "synthetic"
            || ack.time.timeline_id.as_str() != scope.str_field("timeline")?
            || ack.time.ticks_ns % 1_000_000 != 0
            || ms < links[i].ms
            || admission_revision <= links[i].event.financial_revision
            || links
                .get(i + 1)
                .is_some_and(|next| admission_revision >= next.event.financial_revision)
            || ack.native_trade_id.is_some()
            || ack.claim_position.is_some()
            || ack.gross_quote.is_some()
            || !ack.qty.is_zero()
            || !ack.fee.is_zero()
            || ack.fee_asset.as_str() != "USDT"
            || !ack.price.is_positive()
            || ack.client_order_id.is_empty()
            || !ack
                .venue_order_id
                .parse::<i64>()
                .is_ok_and(|v| v > 0 && v.to_string() == ack.venue_order_id)
            || !native.insert((ack.instrument.clone(), ack.venue_order_id.clone()))
            || !clients.insert(ack.client_order_id.clone())
            || !orders.insert(logical)
            || generation != links[i].event.auth_generation
            || SendAttemptId::derive(logical, generation, 0).0 != digest(row, "attempt")?
            || !matches!(row.str_field("side")?, "BUY" | "SELL")
            || !amount(row, "quantity")?.is_positive()
        {
            return Err(invalid());
        }
        let owner = field(row, "owner")?;
        let name = owner.str_field("book")?;
        match owner.str_field("kind")? {
            "PERSONAL" if name == DESK => {
                owner.config_fields(
                    "desk owner",
                    &["kind", "book", "request", "request_id", "request_digest"],
                )?;
                let request = field(owner, "request")?;
                let pin = Digest::of_json(request);
                let id = Json::object()
                    .set("schema", Json::str("personal-order/1"))
                    .set("domain", field(scope, "risk_domain")?.clone())
                    .set("digest", Json::str(pin.hex()));
                let terms = field(request, "order")?;
                // The optional second personal receipt has already passed
                // the reservation and clock checks in late_desk_holds.
                let after_draw = i + 1 == links.len()
                    && matches!(links[i].command.action, CapitalAction::Allocate { .. });
                if i != cut && !after_draw
                    || request.str_field("account_scope")? != scope.str_field("account")?
                    || request.str_field("request_id")?.is_empty()
                    || !requests.insert(request.str_field("request_id")?)
                    || terms.str_field("order_type")? != "LIMIT"
                    || terms.str_field("time_in_force")? != "GTC"
                    || terms.str_field("instrument")? != ack.instrument.as_str()
                    || terms.str_field("side")? != row.str_field("side")?
                    || terms.str_field("quantity_kind")? != "BASE"
                    || amount(terms, "quantity")? != amount(row, "quantity")?
                    || Price::parse(terms.str_field("price")?)? != ack.price
                    || owner.str_field("request_digest")? != pin.hex()
                    || request.str_field("request_id")? != owner.str_field("request_id")?
                    || request.uint_field::<u64>("authorization_generation")? != generation
                    || Digest::of_json(&id) != logical.0
                {
                    return Err(invalid());
                }
            }
            "STRATEGY" => {
                owner.config_fields(
                    "strategy owner",
                    &[
                        "kind",
                        "book",
                        "task_id",
                        "owner",
                        "decision",
                        "proposal_digest",
                        "proposal",
                    ],
                )?;
                let activation = active.get(name).ok_or_else(invalid)?;
                let c = activation.contract;
                let book = field(books, name)?;
                verify_decision(row, owner, c, &ack, logical)?;
                if i < activation.index
                    || ms >= c.expires_at_ms
                    || ack.instrument.as_str() != c.definition.str_field("instrument")?
                    || field(owner, "owner")? != &activation.owner
                    || field(owner, "task_id")? != field(book, "task_id")?
                    || ack.price.mul_qty_ceil(amount(row, "quantity")?.to_qty()?)?
                        > c.desk_order_cap()?
                {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

impl EconomicCore {
    /// Pass the same verified claim set used for the funding projection.
    /// A delayed discovery must not move the historical cash boundary.
    pub fn verify_spot_funding_window(
        funding: &Json,
        claims: &[Json],
        at_ms: i64,
        history: Option<&Json>,
    ) -> Result<()> {
        match funding.str_field("schema")? {
            "myrmeon-spot-funding/1" => return Ok(()),
            "myrmeon-spot-funding/2" => {}
            _ => return Err(invalid()),
        }
        let link = array(funding, "links")?.last().ok_or_else(invalid)?;
        let payload = field(field(field(link, "body")?, "event")?, "payload")?;
        if !matches!(
            field(payload, "command")?.str_field("action")?,
            "ALLOCATE" | "REVOKE"
        ) {
            return Ok(());
        }
        let mut boundary = payload.int_field("authority_time_ms")?;
        for claim in claims {
            let ack = field(field(claim, "body")?, "ack")?;
            let ms = field(ack, "time")?.int_field("ticks_ns")? / 1_000_000;
            boundary = boundary.max(ms);
        }
        if at_ms <= boundary {
            return Err(invalid());
        }
        if let Some(doc) = history {
            if doc.int_field("through_ms")? != at_ms || doc.int_field("from_id")? != 0 {
                return Err(invalid());
            }
            for listing in field(doc, "symbols")?
                .as_object()
                .ok_or_else(invalid)?
                .values()
            {
                for trade in array(listing, "myTrades")? {
                    if trade.int_field("time")? <= boundary {
                        return Err(invalid());
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn resolve(funding: &Json, claims: &[Json]) -> Result<Json> {
    funding.config_fields(
        "Spot funding proof",
        &["schema", "opening", "links", "head"],
    )?;
    if funding.str_field("schema")? != "myrmeon-spot-funding/2"
        || claims.is_empty()
        || claims.len() > MAX_ROWS
    {
        return Err(invalid());
    }
    let opening = sealed(field(funding, "opening")?)?;
    opening.config_fields(
        "Spot opening",
        &["schema", "scope", "total", "quote", "books", "capital_head"],
    )?;
    let scope = field(opening, "scope")?;
    scope.config_fields(
        "Spot scope",
        &[
            "account",
            "venue",
            "product",
            "native_account_uid",
            "risk_domain",
            "domain",
            "run",
            "timeline",
            "writer_epoch",
        ],
    )?;
    DomainId::new(scope.str_field("domain")?)?;
    if opening.str_field("schema")? != "myrmeon-spot-funding/1"
        || opening.str_field("quote")? != "USDT"
        || scope.str_field("account")? != "synthetic"
        || scope.str_field("venue")? != "binance"
        || scope.str_field("product")? != "SPOT"
        || scope.int_field("native_account_uid")? != 7819
        || scope.int_field("writer_epoch")? != 1
    {
        return Err(invalid());
    }
    let links = chain(funding, scope)?;
    let CapitalAction::Authorize(grant) = &links[0].command.action else {
        return Err(invalid());
    };
    let (admissions, revocation) = admission_links(&links, claims)?;
    let late_hold = late_desk_holds(admissions, claims)?;
    let (books, active, cut) = project(admissions, revocation, opening, grant, late_hold)?;
    verify_claims(claims, admissions, cut, scope, &books, &active)?;
    Ok(opening.clone().set("books", books))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_bid_cannot_spend_the_earlier_reservation_or_change_the_draw() {
        let earlier = Cash::parse("5.25525").unwrap();
        let holds = DeskHolds {
            at_allocation: earlier,
            after_allocation: Cash::parse("4.2").unwrap(),
        };
        assert_eq!(
            holds.validate(Cash::parse("9.45525").unwrap()).unwrap(),
            earlier
        );
        assert!(holds.validate(Cash::parse("9.45524999").unwrap()).is_err());
    }

    #[test]
    fn revoke_closes_the_observation_window_even_after_the_last_ack() {
        let funding = Json::parse(
            r#"{"schema":"myrmeon-spot-funding/2","links":[{"body":{"event":{
            "payload":{"authority_time_ms":130,"command":{"action":"REVOKE"}}}}}]}"#,
        )
        .unwrap();
        let claims = [Json::parse(r#"{"body":{"ack":{"time":{"ticks_ns":110000000}}}}"#).unwrap()];
        let verify = |ms, history: Option<&Json>| {
            EconomicCore::verify_spot_funding_window(&funding, &claims, ms, history)
        };
        for time in [110, 120, 129, 130, 131] {
            assert_eq!(verify(time, None).is_ok(), time > 130);
            let history = Json::object()
                .set("through_ms", Json::int(160))
                .set("from_id", Json::int(0))
                .set(
                    "symbols",
                    Json::object().set(
                        "BTCUSDT",
                        Json::object().set(
                            "myTrades",
                            Json::array(vec![Json::object().set("time", Json::int(time))]),
                        ),
                    ),
                );
            assert_eq!(verify(160, Some(&history)).is_ok(), time > 130);
        }
    }

    #[test]
    fn later_draw_rejects_earlier_and_tied_trades_in_any_symbol() {
        let funding = Json::parse(
            r#"{"schema":"myrmeon-spot-funding/2","links":[{"body":{"event":{
            "payload":{"authority_time_ms":100,"command":{"action":"ALLOCATE"}}}}}]}"#,
        )
        .unwrap();
        let old = Json::parse(r#"{"schema":"myrmeon-spot-funding/1"}"#).unwrap();
        let earlier = Json::parse(
            r#"{"schema":"myrmeon-spot-funding/2","links":[{"body":{"event":{
            "payload":{"authority_time_ms":100,"command":{"action":"ACTIVATE_CONTRACT"}}}}}]}"#,
        )
        .unwrap();
        let window = |f: &Json, ms, h: Option<&Json>| {
            EconomicCore::verify_spot_funding_window(f, &[], ms, h)
        };
        let claims = [Json::parse(r#"{"body":{"ack":{"time":{"ticks_ns":105000000}}}}"#).unwrap()];
        let late = |ms, h: Option<&Json>| {
            EconomicCore::verify_spot_funding_window(&funding, &claims, ms, h)
        };
        assert!(late(105, None).is_err());
        assert!(late(106, None).is_ok());
        assert!(window(&funding, 100, None).is_err());
        assert!(window(&funding, 101, None).is_ok());
        for time in [99, 100, 101, 104, 105, 106] {
            let history = Json::object()
                .set("through_ms", Json::int(110))
                .set("from_id", Json::int(0))
                .set(
                    "symbols",
                    Json::object()
                        .set(
                            "BTCUSDT",
                            Json::object().set("myTrades", Json::array(vec![])),
                        )
                        .set(
                            "ETHUSDT",
                            Json::object().set(
                                "myTrades",
                                Json::array(vec![Json::object().set("time", Json::int(time))]),
                            ),
                        ),
                );
            assert_eq!(window(&funding, 110, Some(&history)).is_ok(), time > 100);
            assert_eq!(late(110, Some(&history)).is_ok(), time > 105);
            assert!(window(&old, 110, Some(&history)).is_ok());
            assert!(window(&earlier, 110, Some(&history)).is_ok());
            assert!(window(&funding, 111, Some(&history)).is_err());
            assert!(window(&funding, 110, Some(&history.set("from_id", Json::int(9)))).is_err());
        }
    }
}
