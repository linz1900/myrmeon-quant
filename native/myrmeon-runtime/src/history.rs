//! Read-only history from the exact persisted Paper installation and Journal stream.
use crate::{
    journal::JournalConfig,
    jsonutil,
    recovery::{
        load_durable_epochs, replay_durable_epochs, DurableEpoch, RecoveryConfig,
        DEFAULT_MAX_REPLAY_EVENTS,
    },
    service::{configured_core, install_opening_state, ServiceConfig},
};
use myrmeon_core::{
    capital::CapitalOrderOwnership,
    core::EconomicCore,
    error::{EconError, Result},
    event::{DecisionProposal, DecisionReceipt, Disposition, DomainEvent, DomainEventType},
    ids::{Digest, LogicalOrderId, Mode, Product, StrategyId},
    json::Json,
    oms::OrderEntry,
    strategy::StrategyManifest,
    time::TimelineId,
};
use myrmeon_platform::pg::PgConnection;
use std::{
    collections::BTreeSet,
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

fn unavailable(reason: &str) -> EconError {
    EconError::InvalidInput(reason.into())
}

fn lane_file(lane: &Path, path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .map_err(|_| unavailable("HISTORY_FILE_UNAVAILABLE"))?;
    if !path.starts_with(lane) || !path.is_file() {
        return Err(unavailable("HISTORY_FILE_OUTSIDE_LANE"));
    }
    Ok(path)
}

fn page(items: impl Iterator<Item = Json>, offset: usize, limit: usize) -> (Json, Json) {
    format_page(items.skip(offset).take(limit + 1).collect(), offset, limit)
}

fn format_page(mut rows: Vec<Json>, offset: usize, limit: usize) -> (Json, Json) {
    let next = if rows.len() > limit {
        rows.truncate(limit);
        Json::int((offset + limit) as i64)
    } else {
        Json::Null
    };
    (Json::array(rows), next)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Anchor {
    epoch: u64,
    after_sequence: u64,
}

struct Install<'a> {
    row: &'a Json,
    owner: StrategyId,
    anchor: Anchor,
    stream: &'a str,
    version: &'a str,
    validation: &'a str,
}

impl<'a> Install<'a> {
    fn load(row: &'a Json, config: &ServiceConfig) -> Result<Self> {
        let mismatch = || unavailable("HISTORY_INSTALLATION_IDENTITY_MISMATCH");
        let policy = config
            .strategy_management
            .as_ref()
            .ok_or_else(|| unavailable("PAPER_MANAGEMENT_POLICY_REQUIRED"))?;
        let owner = StrategyId::new(row.str_field("strategy_id")?)?;
        if !policy
            .get("managed_strategies")
            .and_then(Json::as_array)
            .is_some_and(|rows| rows.iter().any(|row| row.as_str() == Some(owner.as_str())))
        {
            return Err(unavailable("NOT_AUTHORIZED_STRATEGY"));
        }

        let timeline = row
            .get("order_timeline")
            .ok_or_else(|| unavailable("HISTORY_INSTALLATION_UNBOUND"))?;
        let stream = timeline.str_field("stream_id")?;
        let scope = row.get("execution_scope").ok_or_else(mismatch)?;
        let instrument = scope.str_field("instrument")?;
        let instrument_allowed = config.instrument == instrument
            || config
                .spot_instruments
                .get(instrument)
                .is_some_and(|(_, owners)| owners.contains(owner.as_str()));
        if row.str_field("management_principal")? != policy.str_field("principal")?
            || row.bool_field("production_execution")?
            || timeline.str_field("schema")? != "myrmeon-order-journal-scope/1"
            || timeline.str_field("account")? != config.account
            || timeline.str_field("scope")? != config.scope.as_str()
            || timeline.str_field("logical_run")? != config.logical_run
            || stream != RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain)
            || timeline.str_field("quote_asset")? != config.quote
            || scope.str_field("venue")? != config.venue_name
            || scope.str_field("product")? != config.product.as_str()
            || !instrument_allowed
        {
            return Err(mismatch());
        }

        let epoch = u64::try_from(timeline.int_field("epoch")?)
            .ok()
            .filter(|epoch| *epoch > 0)
            .ok_or_else(|| unavailable("HISTORY_INSTALLATION_UNBOUND"))?;
        let after_sequence = u64::try_from(timeline.int_field("after_sequence")?)
            .map_err(|_| unavailable("HISTORY_INSTALLATION_UNBOUND"))?;
        let version = row.str_field("strategy_version")?;
        let validation = row.str_field("validation_digest")?;
        if version.is_empty() || Digest::parse_hex(validation).is_err() {
            return Err(mismatch());
        }
        Ok(Self {
            row,
            owner,
            anchor: Anchor {
                epoch,
                after_sequence,
            },
            stream,
            version,
            validation,
        })
    }

    fn has_own_ledger(&self, config: &ServiceConfig) -> bool {
        self.row.get("previous_validation_digest").is_none()
            && match self.row.get("exclusive_install_ledger") {
                Some(Json::Bool(exclusive)) => *exclusive,
                None => {
                    self.anchor.after_sequence == 0
                        && !config
                            .inventory
                            .iter()
                            .any(|(owner, _, _, _)| owner == self.owner.as_str())
                }
                _ => false,
            }
    }
}

fn validate_anchor(anchor: Anchor, epochs: &[DurableEpoch]) -> Result<usize> {
    let mut before_epoch = 0;
    let mut through_epoch = 0;
    for epoch in epochs
        .iter()
        .take_while(|epoch| epoch.epoch <= anchor.epoch)
    {
        through_epoch = epoch.durable_prefix;
        if epoch.epoch < anchor.epoch {
            before_epoch = through_epoch;
        }
    }
    // The sequence is absolute. When the saved epoch emitted no durable events,
    // the installation can only have been anchored at the previous epoch's head.
    if !(before_epoch..=through_epoch).contains(&anchor.after_sequence) {
        return Err(unavailable("HISTORY_INSTALLATION_ANCHOR_UNAVAILABLE"));
    }
    usize::try_from(anchor.after_sequence)
        .map_err(|_| unavailable("HISTORY_INSTALLATION_ANCHOR_UNAVAILABLE"))
}

fn resolve_install<'a>(
    registry: &'a Json,
    config: &ServiceConfig,
    id: &str,
) -> Result<(Install<'a>, Option<Anchor>)> {
    let mismatch = || unavailable("HISTORY_REGISTRY_IDENTITY_MISMATCH");
    if registry.str_field("schema")? != "myrmeon-paper-registry/1"
        || registry.str_field("scope")? != config.scope.as_str()
        || registry.str_field("domain")? != config.risk_domain
    {
        return Err(mismatch());
    }
    let entries = registry
        .get("entries")
        .and_then(Json::as_object)
        .ok_or_else(mismatch)?;
    let history = registry
        .get("history")
        .map(|history| history.as_object().ok_or_else(mismatch))
        .transpose()?;
    let rows = || {
        entries
            .iter()
            .map(|(key, row)| (key.as_str(), row, false))
            .chain(
                history
                    .into_iter()
                    .flatten()
                    .map(|(key, row)| (key.as_str(), row, true)),
            )
    };

    let mut exact = rows().filter(|(key, row, archived)| {
        row.str_field("install_id") == Ok(id) || (*archived && *key == id)
    });
    let (key, row, archived) = exact
        .next()
        .ok_or_else(|| unavailable("HISTORY_INSTALLATION_UNAVAILABLE"))?;
    if exact.next().is_some() {
        return Err(unavailable("HISTORY_INSTALLATION_AMBIGUOUS"));
    }
    let install = Install::load(row, config)?;
    if row.str_field("install_id")? != id
        || key != if archived { id } else { install.owner.as_str() }
    {
        return Err(mismatch());
    }

    // A replacement explicitly records the previous installation's validation digest.
    // Find that link in the saved registry and use the replacement's own Journal anchor.
    // The same artifact can recur after an intervening install, so its earliest later
    // link is the successor. Never extend an archived interval without that boundary.
    let mut successor = None;
    for (_, candidate, _) in rows().filter(|(_, candidate, _)| {
        candidate.str_field("previous_validation_digest") == Ok(install.validation)
    }) {
        let next = Install::load(candidate, config)?;
        if next.owner != install.owner || next.stream != install.stream {
            return Err(mismatch());
        }
        if next.anchor < install.anchor {
            continue;
        }
        if next.anchor == install.anchor
            || next.anchor.after_sequence < install.anchor.after_sequence
            || successor == Some(next.anchor)
        {
            return Err(unavailable("HISTORY_INSTALLATION_BOUNDARY_AMBIGUOUS"));
        }
        successor =
            Some(successor.map_or(next.anchor, |previous: Anchor| previous.min(next.anchor)));
    }
    if archived != successor.is_some() {
        return Err(unavailable("HISTORY_INSTALLATION_BOUNDARY_UNAVAILABLE"));
    }
    Ok((install, successor))
}

fn checked_receipt(
    event: &DomainEvent,
    owner: &StrategyId,
    version: &str,
    expected_mode: Mode,
) -> Result<(DecisionProposal, DecisionReceipt)> {
    let mismatch = || unavailable("HISTORY_DECISION_IDENTITY_MISMATCH");
    let proposal = DecisionProposal::from_json(
        event
            .payload
            .get("original_proposal")
            .ok_or_else(mismatch)?,
    )?;
    let receipt = DecisionReceipt::from_json(event.payload.get("receipt").ok_or_else(mismatch)?)?;
    // Validate the recorded version as part of the durable decision key. Selection
    // comes from the registry installation and interval even when a version recurs.
    if proposal.strategy_instance != *owner
        || proposal.decision_key.strategy_id != *owner
        || proposal.decision_key.strategy_version != version
        || proposal.logical_run != event.logical_run
        || proposal.trigger_key.mode != expected_mode
        || proposal.decision_key.as_string() != receipt.decision_key
        || event.payload.str_field("decision_key")? != receipt.decision_key
        || proposal.payload_digest()
            != Digest::parse_hex(event.payload.str_field("payload_digest")?)?
        || receipt.economic_revision != event.financial_revision
    {
        return Err(mismatch());
    }
    let consistent = match (&event.event_type, &receipt.disposition) {
        (DomainEventType::DecisionAccepted, Disposition::Accepted) => {
            proposal.auth_generation == event.auth_generation
                && event.sequence.checked_add(receipt.order_refs.len() as u64)
                    == Some(receipt.accepted_cursor)
        }
        (DomainEventType::DecisionRejected, Disposition::Rejected { .. }) => {
            receipt.order_refs.is_empty()
                && event.sequence.checked_sub(1) == Some(receipt.accepted_cursor)
        }
        _ => false,
    };
    if !consistent {
        return Err(mismatch());
    }
    Ok((proposal, receipt))
}

fn installed_orders_and_decisions(
    events: &[&DomainEvent],
    owner: &StrategyId,
    version: &str,
    expected_mode: Mode,
    binding: Option<&CapitalOrderOwnership>,
    decision_page: Option<RangeInclusive<usize>>,
) -> Result<(Vec<LogicalOrderId>, Vec<Json>)> {
    let mismatch = || unavailable("HISTORY_ORDER_IDENTITY_MISMATCH");
    let recorded_owner = binding.map(CapitalOrderOwnership::to_json);
    let mut seen_orders = BTreeSet::new();
    let mut order_ids = Vec::new();
    let mut decisions = Vec::new();
    let mut decision_index = 0;
    let mut installed_until = 0;
    for (index, event) in events.iter().copied().enumerate() {
        if event.strategy_instance.as_ref() != Some(owner) {
            continue;
        }
        if event.event_type == DomainEventType::OrderInstalled {
            if index >= installed_until {
                return Err(mismatch());
            }
            continue;
        }
        if !matches!(
            event.event_type,
            DomainEventType::DecisionAccepted | DomainEventType::DecisionRejected
        ) {
            continue;
        }

        let (proposal, receipt) = checked_receipt(event, owner, version, expected_mode)?;
        if recorded_owner.is_some() && !receipt.order_refs.is_empty()
            && event.payload.get("capital_order_owner") != recorded_owner.as_ref()
        {
            return Err(mismatch());
        }
        installed_until = index + 1 + receipt.order_refs.len();
        for (order_index, order_ref) in receipt.order_refs.iter().enumerate() {
            let id = order_ref.logical_order_id;
            let installed = events.get(index + 1 + order_index).ok_or_else(mismatch)?;
            if installed.event_type != DomainEventType::OrderInstalled
                || installed.order_ref != Some(id)
                || installed.strategy_instance.as_ref() != Some(owner)
                || installed.stream_epoch != event.stream_epoch
                || installed.auth_generation != event.auth_generation
                || installed.payload.str_field("decision_key")? != receipt.decision_key
                || order_ref.strategy_instance != *owner
                || order_ref.mode != expected_mode
                || order_ref.domain != event.domain_id
                || order_ref.auth_generation != event.auth_generation
                || order_ref.economic_revision != event.financial_revision
                || order_ref.logical_payload_digest
                    != Digest::parse_hex(event.payload.str_field("payload_digest")?)?
                || !seen_orders.insert(id)
            {
                return Err(mismatch());
            }
            order_ids.push(id);
        }
        if decision_page
            .as_ref()
            .is_some_and(|page| page.contains(&decision_index))
        {
            let risk_reason = match &receipt.disposition {
                Disposition::Rejected { code } if code == "RISK_RESTRICTED" => event.payload
                    .get("detail").and_then(Json::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')),
                _ => None,
            };
            let decision = match &receipt.disposition {
                Disposition::Rejected { code } => Json::object()
                    .set("failure", admission_failure(risk_reason.unwrap_or(code))),
                _ => Json::object(),
            };
            decisions.push(
                decision
                    .set("kind", Json::str(event.event_type.as_str()))
                    .set("ordinal", Json::int(event.sequence as i64))
                    .set("sequence", Json::int(event.sequence as i64))
                    .set("stream_epoch", Json::int(event.stream_epoch as i64))
                    .set("event_id", Json::str(event.event_id.hex()))
                    .set("logical_ns", Json::int(event.logical_time.ticks_ns))
                    .set("decision", Json::str(receipt.decision_key))
                    .set("disposition", receipt.disposition.to_json())
                    .set("risk_reason", risk_reason.map_or(Json::Null, Json::str))
                    .set("orders", Json::int(receipt.order_refs.len() as i64))
                    .set(
                        "economic_revision",
                        Json::int(receipt.economic_revision as i64),
                    )
                    .set("accepted_cursor", Json::int(receipt.accepted_cursor as i64))
                    .set(
                        "actions",
                        Json::array(
                            proposal
                                .actions
                                .iter()
                                .map(|action| action.to_json())
                                .collect(),
                        ),
                    ),
            );
        }
        decision_index += 1;
    }
    Ok((order_ids, decisions))
}

mod order_activity;
mod contract_economics;

// Isolate the accounting projection for simulator books without a desktop
// manifest. The desktop path still verifies the full binding and order set.
#[cfg(test)]
pub(crate) fn project_test_inventory(
    core: &EconomicCore, events: &[DomainEvent], contract: &str,
) -> Result<Json> {
    let orders: Vec<_> = core.orders().filter(|(id, _)| {
        core.capital().order_owner(id).is_some_and(|owner| owner.contract_id == contract)
    }).collect();
    let binding = core.capital().order_owner(orders[0].0).unwrap();
    let events = events.iter().collect::<Vec<_>>();
    Ok(contract_economics::project(core, binding, &orders, &events, &Default::default())?
        .get("origin_inventory").unwrap().clone())
}
// Exercise the arithmetic on real simulator fills without fabricating a
// capital contract for a personal or otherwise unbound test order.
#[cfg(test)]
pub(crate) fn test_order_movements(core: &EconomicCore, events: &[DomainEvent], owner: &str) -> Result<Json> {
    let id = myrmeon_core::ids::StrategyId::new(owner)?;
    let orders = core.orders().filter(|(_, order)| order.strategy == id).collect::<Vec<_>>();
    contract_economics::project_orders(core, &id, &orders, &events.iter().collect::<Vec<_>>(), None)
}
mod contract_orders;

fn finish(response: Json, data: Json, next: Json) -> Json {
    response
        .set("data", data)
        .set("next_offset", next)
        .set("observed_at_ns", Json::int(jsonutil::now_ns()))
}

pub(crate) fn admission_failure(code: &str) -> Json {
    let category = if !code.is_empty() && code.len() <= 96
        && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    { code } else { "UNCLASSIFIED" };
    Json::object().set("source", Json::str("local"))
        .set("stage", Json::str("ADMISSION")).set("category", Json::str(category))
}

// Recorded transport facts are independent of the economic order state.
// A missing cancellation after an unclean epoch boundary is never a retry grant.
pub(crate) fn with_order_facts(row: Json, core: &EconomicCore, order: &OrderEntry) -> Json {
    let cancel = if core.cancel_tail_uncertain(&order.id) {
        Json::str("CANCEL_HISTORY_UNVERIFIED")
    } else if order.cancel_attempt.is_none() {
        Json::Null
    } else {
        Json::str(order.cancel_transport.map_or("PENDING", |kind| kind.as_str()))
    };
    // Account activity, contract status and replayed history share the original
    // sizing terms. Fills and releases change the hold, never the budget.
    let mut row = if let Some(budget) = order.buy_budget {
        let asset = if order.product == Product::Spot {
            core.config().quote.as_str()
        } else {
            "pUSD"
        };
        budget.write_for(order.product, row).set("budget_asset", Json::str(asset))
    } else {
        row
    };
    if order.state == myrmeon_core::oms::OrderState::ProvenNotSent {
        if let Some((wire, local, detail)) = core.unsent_cause(&order.id) {
            let category = detail.or_else(|| crate::gateway::diagnostic_not_sent(
                myrmeon_core::event::TransportKind::ProvenNotSent, wire)).unwrap_or("UNCLASSIFIED");
            row = row.set("failure", Json::object()
                .set("source", Json::str("local"))
                .set("stage", Json::str(if local { "SERVICE_BEFORE_HANDOFF" } else { "GATEWAY_BEFORE_WRITE" }))
                .set("category", Json::str(category)));
        }
    }
    row.set("writer_started", Json::Bool(order.writer_started))
        .set("handed_off", Json::Bool(order.handed_off))
        .set("cancel_state", cancel)
        .set("liability", Json::str(core.order_liability(order)))
}

// Count only the orders whose original IDs were verified for this scope. The
// state counts describe the current order state, not events in its short timeline.
pub(crate) fn execution_metrics<'a>(
    core: &EconomicCore,
    orders: impl Iterator<Item = &'a OrderEntry>,
) -> Json {
    use myrmeon_core::oms::OrderState;
    let (mut count, mut fills, mut unresolved, mut unknown, mut failed, mut partial) =
        (0, 0, 0, 0, 0, 0);
    for order in orders {
        count += 1;
        fills += order.fills.len() as i64;
        unresolved += i64::from(core.order_liability_unresolved(order));
        match order.state {
            OrderState::Unknown => unknown += 1,
            OrderState::Rejected | OrderState::ProvenNotSent => failed += 1,
            OrderState::PartiallyFilled => partial += 1,
            _ => {}
        }
    }
    Json::object()
        .set("orders", Json::int(count))
        .set("fills", Json::int(fills))
        .set("unresolved_orders", Json::int(unresolved))
        .set("unknown_orders", Json::int(unknown))
        .set("failed_orders", Json::int(failed))
        .set("partially_filled_orders", Json::int(partial))
}

fn activity_page(
    response: Json,
    events: &[&DomainEvent],
    core: &EconomicCore,
    orders: &[(&LogicalOrderId, &OrderEntry)],
    owner: &StrategyId,
    offset: usize,
    limit: usize,
) -> Result<Json> {
    let totals = execution_metrics(core, orders.iter().map(|(_, order)| *order));
    let (data, next) = match response.str_field("section")? {
        "orders" => order_activity::orders_page(core, orders, events, owner, offset, limit),
        "fills" => page(
            orders.iter().flat_map(|(id, order)| {
                order.fills.iter().map(move |fill| {
                    fill.to_state_json()
                        .set("order_id", Json::str(id.hex()))
                        .set("instrument", Json::str(order.instrument.as_str()))
                })
            }),
            offset,
            limit,
        ),
        _ => return Err(unavailable("HISTORY_SECTION_UNAVAILABLE")),
    };
    Ok(finish(response.set("execution_metrics", totals), data, next))
}

fn project_book_section(
    config: &ServiceConfig,
    core: &EconomicCore,
    orders: &[(&LogicalOrderId, &OrderEntry)],
    owner: &StrategyId,
    section: &str,
    offset: usize,
    limit: usize,
) -> Result<(Json, Json)> {
    let ledger = || {
        core.ledger()
            .strategy(owner)
            .ok_or_else(|| unavailable("HISTORY_LEDGER_UNAVAILABLE"))
    };
    Ok(match section {
        "positions" => {
            let spot = ledger()?.lots.iter().cloned().map(|lot| {
                lot.to_state_json()
                    .set("product", Json::str(config.product.as_str()))
            });
            let perp = core
                .perp()
                .strategies()
                .filter(|(strategy, _)| *strategy == owner)
                .flat_map(|(_, by_instrument)| by_instrument.values())
                .map(|position| {
                    position
                        .to_state_json()
                        .set("product", Json::str("PERPETUAL"))
                });
            page(spot.chain(perp), offset, limit)
        }
        "assets" => (ledger()?.assets.to_state_json(), Json::Null),
        "fees" => {
            let book = ledger()?;
            (
                Json::object()
                    .set("quote_asset", Json::str(&config.quote))
                    .set("quote_fees", Json::str(book.fees_paid.to_canonical()))
                    .set(
                        "non_quote_fees",
                        Json::array(
                            book.non_quote_fees
                                .iter()
                                .map(|(asset, fee)| {
                                    Json::object()
                                        .set("asset", Json::str(asset.as_str()))
                                        .set("amount", Json::str(fee.to_canonical()))
                                })
                                .collect(),
                        ),
                    ),
                Json::Null,
            )
        }
        "performance" => {
            let book = ledger()?;
            (
                core.realized_performance(&*owner)?
                    .set(
                        "lifetime_bought",
                        Json::str(book.lifetime_bought.to_canonical()),
                    )
                    .set(
                        "lifetime_sold",
                        Json::str(book.lifetime_sold.to_canonical()),
                    )
                    .set(
                        "execution_metrics",
                        execution_metrics(core, orders.iter().map(|(_, order)| *order)),
                    ),
                Json::Null,
            )
        }
        _ => unreachable!(),
    })
}

pub fn read(lane: &Path, id: &str, section: &str, offset: usize, limit: usize) -> Result<Json> {
    if !(1..=100).contains(&limit) || offset > i64::MAX as usize - limit {
        return Err(unavailable("HISTORY_PAGE_INVALID"));
    }
    if !matches!(
        section,
        "orders" | "fills" | "assets" | "positions" | "fees" | "performance" | "decisions"
    ) {
        return Err(unavailable("HISTORY_SECTION_UNAVAILABLE"));
    }
    if id.is_empty() || id.len() > 128 {
        return Err(unavailable("HISTORY_INSTALLATION_ID_INVALID"));
    }
    if !lane.is_absolute() {
        return Err(unavailable("HISTORY_LANE_INVALID"));
    }
    let lane = lane
        .canonicalize()
        .map_err(|_| unavailable("HISTORY_LANE_UNAVAILABLE"))?;
    let config = ServiceConfig::load(&lane_file(&lane, &lane.join("service.json"))?)?;
    if config.mode != Mode::Paper {
        return Err(unavailable("HISTORY_LANE_NOT_PAPER"));
    }
    let registry_path = lane_file(
        &lane,
        &config.status_file.with_extension("paper-registry.json"),
    )?;
    let registry = jsonutil::load(&registry_path)?;
    let (install, successor) = resolve_install(&registry, &config, id)?;
    let wants_decisions = section == "decisions";
    if !matches!(section, "orders" | "fills" | "decisions")
        && (successor.is_some() || !install.has_own_ledger(&config))
    {
        return Err(unavailable("HISTORY_INSTALLATION_LEDGER_SHARED"));
    }

    let mut pg_config = JournalConfig::load(&lane_file(&lane, &lane.join("journal.json"))?)?.pg;
    pg_config.application_name = "myrmeon-history".into();
    let db_error = |_| unavailable("HISTORY_DATABASE_UNAVAILABLE");
    let mut pg = PgConnection::connect(&pg_config).map_err(db_error)?;
    pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .map_err(db_error)?;
    let max_events = config
        .recovery
        .as_ref()
        .and_then(|recovery| recovery.int_field("max_events").ok())
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_REPLAY_EVENTS);
    let epochs = load_durable_epochs(&mut pg, install.stream, None, max_events)?;
    pg.simple_query("COMMIT").map_err(db_error)?;
    // A replacement can be installed while PostgreSQL is being read. Ensure the
    // registry snapshot still describes every installation in the captured prefix.
    if jsonutil::load(&registry_path)? != registry {
        return Err(unavailable("HISTORY_REGISTRY_CHANGED"));
    }
    let head = epochs
        .last()
        .ok_or_else(|| unavailable("HISTORY_DURABLE_PREFIX_UNAVAILABLE"))?;
    let events: Vec<_> = epochs.iter().flat_map(|epoch| &epoch.events).collect();
    let head_event = events
        .last()
        .ok_or_else(|| unavailable("HISTORY_DURABLE_PREFIX_UNAVAILABLE"))?;
    if events
        .iter()
        .any(|event| event.logical_run.as_str() != config.logical_run)
    {
        return Err(unavailable("HISTORY_STREAM_IDENTITY_MISMATCH"));
    }
    let start = validate_anchor(install.anchor, &epochs)?;
    let end = successor
        .map(|anchor| validate_anchor(anchor, &epochs))
        .transpose()?
        .unwrap_or(events.len());
    let interval = events
        .get(start..end)
        .ok_or_else(|| unavailable("HISTORY_INSTALLATION_BOUNDARY_UNAVAILABLE"))?;
    let decision_page = wants_decisions.then_some(offset..=offset + limit);
    let (order_ids, decisions) =
        installed_orders_and_decisions(interval, &install.owner, install.version, Mode::Paper, None, decision_page)?;

    let response = Json::object()
        .set("status", Json::str("HISTORICAL"))
        .set("source", Json::str("journal"))
        .set("mode", Json::str("PAPER"))
        .set("section", Json::str(section))
        .set("install_id", Json::str(id))
        .set("strategy_id", Json::str(install.owner.as_str()))
        .set("strategy_version", Json::str(install.version))
        .set("durable_prefix", Json::int(head.durable_prefix as i64))
        .set("durable_digest", Json::str(head.durable_digest.hex()))
        .set(
            "financial_revision",
            Json::int(head_event.financial_revision as i64),
        );
    if wants_decisions {
        let (data, next) = format_page(decisions, offset, limit);
        return Ok(finish(
            response.set("coverage", Json::str("JOURNAL_ACCEPTED_REJECTED")),
            data,
            next,
        ));
    }

    // Replay the entire verified stream. After the replacement boundary, fills and
    // terminal updates still belong to the original installation by their order refs.
    let mut core = configured_core(&config, &TimelineId::new(config.timeline.clone())?)?;
    install_opening_state(&config, &mut core)?;
    replay_durable_epochs(&epochs, &mut core)?;
    let orders = order_ids
        .iter()
        .map(|id| {
            core.order(id)
                .filter(|order| order.strategy == install.owner)
                .map(|order| (id, order))
                .ok_or_else(|| unavailable("HISTORY_ORDER_IDENTITY_MISMATCH"))
        })
        .collect::<Result<Vec<_>>>()?;
    if matches!(section, "orders" | "fills") {
        return activity_page(
            response.set("order_scope", Json::str("PAPER_INSTALLATION")),
            &events, &core, &orders, &install.owner, offset, limit,
        );
    }
    let (data, next) = project_book_section(&config, &core, &orders, &install.owner, section, offset, limit)?;
    let data = if section == "performance" && config.product == Product::Perpetual {
        let breach = core.paper_maintenance_breach();
        let source = core.paper_margin_policy_source();
        let classification = if breach.is_some() {
            "POST_BREACH_ACCOUNT_FACTS_ONLY_NON_EXECUTABLE"
        } else if source == "UNVERIFIED" {
            "UNVERIFIED_MARGIN_POLICY"
        } else {
            "JOURNAL_SETTLEMENT_ACCOUNTING_ONLY"
        };
        data.set(
            "perp_maintenance",
            Json::object()
                .set("basis", Json::str("DURABLE_JOURNAL_SETTLEMENT"))
                .set("margin_policy_source", Json::str(source))
                .set(
                    "first_confirmed_breach",
                    breach.cloned().unwrap_or(Json::Null),
                )
                .set("performance_classification", Json::str(classification)),
        )
    } else {
        data
    };
    Ok(finish(response, data, next))
}

// The opening owner comes from the reviewed account. Only a static strategy
// has a worker file. Dynamic contracts are identified by their Journal facts.
pub(crate) fn live_identity(lane: &Path, config: &ServiceConfig) -> Result<(StrategyId, Option<String>)> {
    if config.has_manual_book() {
        return Ok((StrategyId::new("desk-tickets")?, None));
    }
    let worker = jsonutil::load(&lane_file(lane, &lane.join("worker.json"))?)?;
    let mismatch = || unavailable("HISTORY_LIVE_WORKER_IDENTITY_MISMATCH");
    let manifest = StrategyManifest::from_json(
        worker.get("manifest").ok_or_else(mismatch)?,
    )?;
    let owner = manifest.strategy_id.clone();
    let version = manifest.strategy_version.clone();
    if version.is_empty()
        || worker.str_field("strategy_id").ok() != Some(owner.as_str())
        || worker.str_field("mode").ok() != Some(config.mode.as_str())
        || worker.str_field("logical_run").ok() != Some(config.logical_run.as_str())
    {
        return Err(mismatch());
    }
    let manifest_digest = manifest.digest().hex();
    if !config.execution_authorizations.is_empty()
        && !config.execution_authorizations.iter().any(|authorization| {
            authorization.strategy_id == owner
                && authorization.strategy_version == version
                && authorization.manifest_digest.hex() == manifest_digest
        })
    {
        return Err(mismatch());
    }
    Ok((owner, Some(version)))
}

/// Read one verified Live lane from the durable prefix of its own Journal stream.
///
/// Identity comes from the prepared lane and the
/// Journal stream derived from risk_domain. No Paper registry, install hash, synthetic
/// anchor or new persistence is involved. Events that cannot be proven to belong to
/// this lane/worker are refused instead of guessed.
pub fn read_live(lane: &Path, section: &str, offset: usize, limit: usize) -> Result<Json> {
    read_live_contract(lane, section, offset, limit, None)
}

pub fn read_live_contract(lane: &Path, section: &str, offset: usize, limit: usize, contract: Option<&str>) -> Result<Json> {
    read_live_snapshot(lane, LivePage { contract, section, offset, limit, overview: false })
}

/// Read the visible full-lane trading records and overview from one durable
/// database snapshot. Contract-specific reads retain their separate selector.
pub fn read_live_view(lane: &Path, section: &str, offset: usize, limit: usize) -> Result<Json> {
    read_live_snapshot(lane, LivePage { contract: None, section, offset, limit, overview: true })
}

fn read_live_snapshot(lane: &Path, page: LivePage<'_>) -> Result<Json> {
    let LivePage { section, offset, limit, contract, overview } = page;
    if !(1..=100).contains(&limit) || offset > i64::MAX as usize - limit {
        return Err(unavailable("HISTORY_PAGE_INVALID"));
    }
    if !matches!(
        section,
        "orders" | "fills" | "assets" | "positions" | "fees" | "performance" | "decisions"
    ) {
        return Err(unavailable("HISTORY_SECTION_UNAVAILABLE"));
    }
    if !lane.is_absolute() {
        return Err(unavailable("HISTORY_LANE_INVALID"));
    }
    let lane = lane
        .canonicalize()
        .map_err(|_| unavailable("HISTORY_LANE_UNAVAILABLE"))?;
    let config = ServiceConfig::load(&lane_file(&lane, &lane.join("service.json"))?)?;
    if !matches!(config.mode, Mode::Live | Mode::LiveControlled) {
        return Err(unavailable("HISTORY_LANE_NOT_LIVE"));
    }
    let opening = live_identity(&lane, &config)?;
    let stream_id = RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain);
    let mut pg_config = JournalConfig::load(&lane_file(&lane, &lane.join("journal.json"))?)?.pg;
    pg_config.application_name = "myrmeon-live-history".into();
    let db_error = |_| unavailable("HISTORY_DATABASE_UNAVAILABLE");
    let mut pg = PgConnection::connect(&pg_config).map_err(db_error)?;
    pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .map_err(db_error)?;
    let max_events = config
        .recovery
        .as_ref()
        .and_then(|recovery| recovery.int_field("max_events").ok())
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_REPLAY_EVENTS);
    let epochs = load_durable_epochs(&mut pg, &stream_id, None, max_events)?;
    pg.simple_query("COMMIT").map_err(db_error)?;
    let head = epochs
        .last()
        .ok_or_else(|| unavailable("HISTORY_DURABLE_PREFIX_UNAVAILABLE"))?;
    let events: Vec<_> = epochs.iter().flat_map(|epoch| &epoch.events).collect();
    let head_event = events
        .last()
        .ok_or_else(|| unavailable("HISTORY_DURABLE_PREFIX_UNAVAILABLE"))?;
    let response = Json::object()
        .set("status", Json::str("HISTORICAL"))
        .set("source", Json::str("journal"))
        .set("mode", Json::str(config.mode.as_str()))
        .set("section", Json::str(section))
        .set(
            "lane_id",
            Json::str(lane.file_name().and_then(|name| name.to_str()).unwrap_or("lane")),
        )
        .set("logical_run", Json::str(&config.logical_run))
        .set("risk_domain", Json::str(&config.risk_domain))
        .set("account", Json::str(&config.account))
        .set("journal_stream", Json::str(&stream_id))
        .set("durable_prefix", Json::int(head.durable_prefix as i64))
        .set("durable_digest", Json::str(head.durable_digest.hex()))
        .set(
            "financial_revision",
            Json::int(head_event.financial_revision as i64),
        );
    // Contract decisions expose original order counts too. Validate them against
    // the same replay as orders and fills, even on a page with no rows.
    let mut burns = contract_economics::Burns::default();
    let core = if overview || section != "decisions" || contract.is_some() {
        let mut core = configured_core(&config, &TimelineId::new(config.timeline.clone())?)?;
        install_opening_state(&config, &mut core)?;
        if contract.is_some() && section == "orders" && config.product == Product::PredictionClaim {
            crate::recovery::replay_durable_epochs_with(&epochs, &mut core, |core, tail| {
                core.replay_batch_observed(tail, |before, event| burns.observe(before, event))
            })?;
        } else {
            replay_durable_epochs(&epochs, &mut core)?;
        }
        Some(core)
    } else {
        None
    };
    project_live_page(&config, opening, &events, core.as_ref(), response, page, &burns)
}

#[derive(Clone, Copy)]
struct LivePage<'a> {
    overview: bool,
    contract: Option<&'a str>,
    section: &'a str,
    offset: usize,
    limit: usize,
}

#[cfg(test)]
pub(crate) fn project_live_contract(
    config: &ServiceConfig,
    events: &[&DomainEvent],
    core: &EconomicCore,
    contract: &str,
    section: &str,
    offset: usize,
    limit: usize,
) -> Result<Json> {
    // In-memory manual opening. Stream metadata is only supplied by the DB reader.
    assert!(config.has_manual_book());
    let opening = live_identity(Path::new("."), config)?;
    project_live_page(config, opening, events, Some(core),
        Json::object().set("section", Json::str(section)),
        LivePage { contract: Some(contract), section, offset, limit, overview: false }, &Default::default())
}

fn project_live_page(
    config: &ServiceConfig,
    (owner, version): (StrategyId, Option<String>),
    events: &[&DomainEvent],
    core: Option<&EconomicCore>,
    response: Json,
    LivePage { contract, section, offset, limit, overview }: LivePage<'_>,
    burns: &contract_economics::Burns,
) -> Result<Json> {
    let mismatch = || unavailable("HISTORY_LIVE_WORKER_IDENTITY_MISMATCH");
    // The account may install multiple strategies. Select the exact durable
    // activation interval, even when successive tickets use the same strategy.
    let mut selected = None;
    let mut end = events.len();
    let mut known = BTreeSet::from([owner.clone()]);
    if contract.is_some() && (!config.personal_books() || !matches!(section, "orders" | "fills" | "decisions")) {
        return Err(mismatch());
    }
    for (index, event) in events.iter().enumerate() {
        if config.personal_books() && event.event_type == DomainEventType::CapitalManagementInstalled {
            if let Some(row) = event.payload.get("command").and_then(|c| c.get("contract")) {
                let definition = row.get("definition").and_then(|v| v.get("manifest")).ok_or_else(mismatch)?;
                let strategy = StrategyId::new(row.str_field("strategy_id")?)?;
                if strategy == owner || definition.str_field("strategy_id")? != strategy.as_str()
                    || Digest::of_json(definition).hex() != row.str_field("manifest_digest")? {
                    return Err(mismatch());
                }
                known.insert(strategy.clone());
                if selected.as_ref().is_some_and(|(_, id, _, _)| *id == strategy) {
                    end = end.min(index);
                }
                if contract == Some(row.str_field("contract_id")?) {
                    if selected.is_some() { return Err(mismatch()); }
                    let binding = contract_orders::activation(event)?;
                    selected = Some((index, strategy, Some(definition.str_field("strategy_version")?.to_owned()), Some(binding)));
                }
            }
        }
        if event.logical_run.as_str() != config.logical_run
            || event.domain_id.as_str() != config.risk_domain
            || event
                .strategy_instance
                .as_ref()
                .is_some_and(|strategy| !known.contains(strategy))
        {
            return Err(unavailable("HISTORY_STREAM_IDENTITY_MISMATCH"));
        }
    }
    let (start, owner, version, binding) = match contract {
        Some(_) => selected.ok_or_else(mismatch)?,
        None => (0, owner, version, None),
    };
    let wants_decisions = section == "decisions";
    let decision_page = wants_decisions.then_some(offset..=offset + limit);
    let (order_ids, decisions) = if let Some(version) = &version {
        installed_orders_and_decisions(&events[start..end], &owner, version, config.mode, binding.as_ref(), decision_page)?
    } else {
        if wants_decisions {
            return Err(unavailable("HISTORY_SECTION_UNAVAILABLE"));
        }
        // Manual installations carry a request identity instead of a strategy
        // decision. Full replay verifies the request, owner and order.
        let ids = events.iter().filter(|event| event.event_type == DomainEventType::OrderInstalled
            && event.payload.str_field("personal_book") == Ok(owner.as_str()))
            .map(|event| event.order_ref.ok_or_else(mismatch))
            .collect::<Result<Vec<_>>>()?;
        (ids, Vec::new())
    };

    if let Some(binding) = binding.as_ref() {
        let core = core.ok_or_else(mismatch)?;
        contract_orders::verify(binding, &order_ids, core.orders().map(|(id, order)| {
            (id, order, core.capital().order_owner(id))
        }))?;
    }
    let response = response
        .set("strategy_id", Json::str(owner.as_str()))
        .set("strategy_version", version.map_or(Json::Null, Json::str));
    let response = match contract {
        Some(id) => response.set("contract_id", Json::str(id)),
        None => response,
    };
    let decision_record = if wants_decisions {
        let (data, next) = format_page(decisions, offset, limit);
        let record = finish(
            response.clone().set("coverage", Json::str("LANE_JOURNAL_ACCEPTED_REJECTED")),
            data,
            next,
        );
        if !overview {
            return Ok(record);
        }
        Some(record)
    } else {
        None
    };

    let core = core.ok_or_else(mismatch)?;
    let orders = order_ids
        .iter()
        .map(|id| {
            core.order(id)
                .filter(|order| order.strategy == owner)
                .map(|order| (id, order))
                .ok_or_else(|| unavailable("HISTORY_ORDER_IDENTITY_MISMATCH"))
        })
        .collect::<Result<Vec<_>>>()?;
    let project = |section: &str, offset: usize| -> Result<Json> {
        let response = response.clone().set("section", Json::str(section)).set("coverage", Json::str("LANE_JOURNAL_STREAM"));
        if matches!(section, "orders" | "fills") {
            let response = match (binding.as_ref(), section, config.product) {
                (Some(owner), "orders", Product::Spot | Product::PredictionClaim | Product::Perpetual)
                    if core.config().descriptor.product == config.product => response.set(
                    "contract_economics",
                    contract_economics::project(core, owner, &orders, events, burns)?,
                ),
                _ => response,
            };
            let scope = if contract.is_some() {
                "LIVE_CONTRACT"
            } else if config.has_manual_book() {
                "LIVE_MANUAL_BOOK"
            } else {
                "LIVE_STRATEGY"
            };
            return activity_page(
                response.set("order_scope", Json::str(scope)),
                events, core, &orders, &owner, offset, limit,
            );
        }
        let (data, next) = project_book_section(config, core, &orders, &owner, section, offset, limit)?;
        Ok(finish(response, data, next))
    };
    if !overview {
        return project(section, offset);
    }
    live_view_pages(section, offset, limit, decision_record, project)
}

fn live_view_pages(
    section: &str,
    offset: usize,
    limit: usize,
    decision_record: Option<Json>,
    project: impl Fn(&str, usize) -> Result<Json>,
) -> Result<Json> {
    // The client asks for one visible page and three summary panels. All
    // share one verified owner, replay and order set. No cache survives the
    // call, so an identity change or a new durable head forces a fresh read.
    let summary = ["performance", "assets", "fills"];
    let mut pages = Vec::with_capacity(4);
    let entry = |offset: usize, record: Json| Json::object()
        .set("offset", Json::int(offset as i64))
        .set("limit", Json::int(limit as i64))
        .set("record", record);
    for name in summary {
        pages.push(entry(0, project(name, 0)?));
    }
    if offset != 0 || !summary.contains(&section) {
        let selected = match decision_record {
            Some(record) => record,
            None => project(section, offset)?,
        };
        pages.push(entry(offset, selected));
    }
    Ok(Json::object()
        .set("schema", Json::str("myrmeon-live-history-view/1"))
        .set("pages", Json::array(pages)))
}

#[cfg(test)]
pub(crate) mod order_metrics_tests;

#[test]
fn history_live_view_projects_distinct_pages_once_and_propagates_errors() {
    let row = |name: &str, start: usize| Json::str(format!("{name}/{start}"));
    for (section, offset, extra) in [
        ("fills", 0, None),
        ("assets", 0, None),
        ("performance", 0, None),
        ("fills", 25, Some("fills/25")),
        ("orders", 0, Some("orders/0")),
        ("decisions", 25, Some("verified decision page")),
    ] {
        let decisions = (section == "decisions").then(|| Json::str("verified decision page"));
        let calls = std::cell::Cell::new(0);
        let view = live_view_pages(section, offset, 25, decisions, |name, start| {
            calls.set(calls.get() + 1);
            Ok(row(name, start))
        }).unwrap();
        assert_eq!(view.str_field("schema"), Ok("myrmeon-live-history-view/1"));
        let pages = view.get("pages").unwrap().as_array().unwrap();
        let mut expected = vec!["performance/0", "assets/0", "fills/0"];
        expected.extend(extra);
        assert_eq!(pages.len(), expected.len());
        assert_eq!(calls.get(), pages.len() - usize::from(section == "decisions"));
        for (i, (page, name)) in pages.iter().zip(expected).enumerate() {
            assert_eq!(page.str_field("record"), Ok(name));
            assert_eq!(page.int_field("offset"), Ok(if i == 3 { offset as i64 } else { 0 }));
            assert_eq!(page.int_field("limit"), Ok(25));
        }
    }
    assert!(live_view_pages("orders", 0, 1, None, |name, start| {
        if name == "assets" { Err(unavailable("HISTORY_LEDGER_UNAVAILABLE")) }
        else { Ok(row(name, start)) }
    }).is_err());
    for (section, offset, limit) in [("missing", 0, 25), ("orders", usize::MAX, 1), ("fills", 0, 101)] {
        assert!(read_live_view(Path::new("."), section, offset, limit).is_err());
    }
}
