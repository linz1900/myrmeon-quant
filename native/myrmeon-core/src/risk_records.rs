//! Low frequency risk decisions form their own Journal stream within the
//! economic prefix. They cannot be silently ignored by an older replay engine.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const CANCEL_SCOPE: &str = "operator-cancel/";
const CANCEL_HISTORY_SCHEMA: &str = "myrmeon-core-native-cancel-tails/1";

#[derive(Clone, Copy, PartialEq, Eq)]
enum CancelHistory {
    Spot,
    Native,
}

impl CancelHistory {
    fn field(self) -> &'static str {
        match self {
            Self::Spot => "uncertain_spot_cancel_tails_v1",
            Self::Native => "uncertain_native_cancel_tails_v1",
        }
    }
}

pub(super) fn cancel_history_schema(state: &Json, base: &'static str) -> Result<&'static str> {
    match (state.get(CancelHistory::Native.field()), state.get("cancel_history_base_schema")) {
        (None, None) => Ok(base),
        (Some(_), Some(Json::Str(value))) if value == base => Ok(CANCEL_HISTORY_SCHEMA),
        _ => Err(invalid_cancel()),
    }
}

// Indexed with the order table so a later cumulative correction can close
// the gate again. A DELETE writer outcome alone cannot release a reservation.
pub(super) fn settled_desk_cancel(order: &OrderEntry) -> bool {
    use crate::event::TransportKind::{CancelHandedOff, CancelPossiblySent};
    order.state == OrderState::Canceled
        && matches!(order.cancel_transport, Some(CancelHandedOff | CancelPossiblySent))
        && order.native_order.is_some()
        && order.venue_order_id.as_ref().is_some_and(|id| !id.is_empty())
        && order.terminal_cumulative_qty == Some(order.filled_qty)
        && order.reserved_cash.is_zero()
        && order.reserved_qty.is_zero()
        && order.reserved_fee.is_zero()
}

const OPERATOR_BINDING: &str = "myrmeon-operator-cancel-binding/1";

fn invalid_cancel() -> EconError {
    EconError::Conflict {
        what: "operator cancellation identity or authority",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Personal,
    Strategy,
}

// Both paths use the same admission and lookup indexes. The order owner
// alone cannot turn a strategy admission into a personal request.
fn order_origin(core: &EconomicCore, order: &OrderEntry) -> Option<Origin> {
    let scope = &core.config.descriptor;
    if !scope.mode.uses_native_venue()
        || order.venue != scope.venue
        || order.product != scope.product
        || core.instrument_base(&order.instrument).is_none()
        || !matches!(
            (order.venue.as_str(), order.product),
            ("binance", Product::Spot | Product::Perpetual) | ("polymarket", Product::PredictionClaim)
        )
        || order.auth_generation == 0
        || order.auth_generation > core.auth_generation()
        || core.client_index.get(order.client_order_id.as_str()) != Some(&order.id)
    {
        return None;
    }
    let strategy = core
        .personal_activity
        .contains_key(&(order.created_logical_ns, 0, Some(order.id)));
    match (core.personal_book.as_ref() == Some(&order.strategy), strategy) {
        (true, false) => Some(Origin::Personal),
        (false, true) if order.strategy.as_str() != crate::capital::DESK => Some(Origin::Strategy),
        _ => None,
    }
}

fn operator_identity(
    core: &EconomicCore,
    order: &OrderEntry,
    command: &str,
    request: Digest,
    previous: Option<SendAttemptId>,
    previous_operator: Digest,
    sequence: u64,
) -> Option<Json> {
    let native = order.venue_order_id.as_deref()?;
    if command.trim().is_empty()
        || native.trim().is_empty()
        || order.native_order.is_none()
        // Both sources derive the attempt from the same key, target and
        // generation. Check older attempts even after a different retry.
        || core.decision(command).is_some_and(|decision| {
            decision.receipt.disposition == Disposition::Accepted
                && decision.original_proposal.as_ref().is_none_or(|p| {
                    p.actions.iter().any(|action| {
                        matches!(action, Action::Cancel {target, ..} if *target == order.id)
                    })
                })
        })
        || core.orders.changes.unproven_cancel_origins.contains(&order.id)
        || core
            .venue_index
            .get(&core.venue_order_key(&order.instrument, native))
            != Some(&order.id)
    {
        return None;
    }
    let origin = match order_origin(core, order)? {
        Origin::Personal => "PERSONAL",
        Origin::Strategy => "STRATEGY",
    };
    Some(
        Json::object()
            .set("schema", Json::str(OPERATOR_BINDING))
            .set("mode", Json::str(core.config.descriptor.mode.as_str()))
            .set(
                "risk_domain",
                Json::str(core.config.descriptor.risk_domain.as_str()),
            )
            .set("origin", Json::str(origin))
            .set("client_order_id", Json::str(order.client_order_id.as_str()))
            .set("venue_order_id", Json::str(native))
            .set("command_id", Json::str(command))
            .set("request", Json::str(request.hex()))
            .set("sequence", Json::int(sequence.try_into().ok()?))
            .set("previous_operator", Json::str(previous_operator.hex()))
            .set(
                "previous_attempt",
                previous.map_or(Json::Null, |id| Json::str(id.hex())),
            ),
    )
}

#[derive(Debug, Clone, Copy)]
struct OperatorBinding {
    id: LogicalOrderId,
    attempt: SendAttemptId,
    desk: bool,
}

// Rebuild the unchanged CancelIntent fields and, on new records, the exact
// dispatch identity. The preceding attempt is independently reconstructed.
fn operator_binding(
    core: &EconomicCore,
    command: &str,
    receipt: &Json,
    previous: Option<SendAttemptId>,
    previous_operator: Digest,
) -> Option<OperatorBinding> {
    let scope = receipt.str_field("scope").ok()?;
    let id = LogicalOrderId(Digest::parse_hex(scope.strip_prefix(CANCEL_SCOPE)?).ok()?);
    let after = receipt.get("after")?;
    let request = Digest::parse_hex(receipt.str_field("request").ok()?).ok()?;
    let order = core.order(&id)?;
    let deadline = after.int_field("deadline_mono_ns").ok()?;
    if deadline <= 0
        || scope != format!("{CANCEL_SCOPE}{}", id.hex())
        || receipt.str_field("request").ok()? != request.hex()
    {
        return None;
    }
    let identity = operator_identity(
        core,
        order,
        command,
        request,
        previous,
        previous_operator,
        receipt.uint_field("sequence").ok()?,
    )?;
    let attempt = crate::cancel::attempt_id(command, id, order.auth_generation);
    let mut record = crate::cancel::binding_record(order, &core.config.descriptor.account, attempt, deadline);
    if after.get("operator_binding").is_some() {
        record = record.set("operator_binding", identity);
    }
    (record == *after && Some(attempt) != previous).then_some(OperatorBinding {
        id,
        attempt,
        desk: order.strategy.as_str() == crate::capital::DESK,
    })
}

// Only persisted evidence belongs here. Live marks, policy evaluation and
// journal durability remain with the existing protection owner. Rebuild these
// counts from the current rows on restore, never from historical receipt count.
#[derive(Clone, Debug, Default)]
struct DeskEvidence {
    cancels: usize,
    policies: usize,
    blocked: usize,
    invalid_binding: bool,
}

fn approved_order(core: &EconomicCore, order: &OrderEntry, approved: &ApprovedOrderRef) -> bool {
    approved.logical_order_id == order.id
        && approved.mode == core.config.descriptor.mode
        && approved.domain == core.config.descriptor.risk_domain
        && approved.strategy_instance == order.strategy
        && approved.client_order_id == order.client_order_id
        && approved.venue == order.venue
        && approved.product == order.product
        && approved.instrument == order.instrument
        && approved.side == order.side
        && approved.price == order.price
        && Cash::from(approved.qty) == order.qty
        && approved.native_order == order.native_order
        && approved.buy_budget == order.buy_budget
        && approved.deadline_mono_ns == order.deadline_mono_ns
        && approved.auth_generation == order.auth_generation
}

fn strategy_origin(core: &EconomicCore, order: &OrderEntry, proposal: &DecisionProposal) -> bool {
    order_origin(core, order) == Some(Origin::Strategy)
        && proposal.strategy_instance == order.strategy
        && proposal.logical_run == core.config.logical_run
        && proposal.trigger_key.mode == core.config.descriptor.mode
        && proposal.auth_generation == order.auth_generation
}

fn strategy_approval(
    core: &EconomicCore,
    order: &OrderEntry,
    key: &str,
    decision: &DecisionRecord,
    approved: &ApprovedOrderRef,
) -> bool {
    let Some(proposal) = decision.original_proposal.as_ref() else {
        return false;
    };
    decision.receipt.disposition == Disposition::Accepted
        && decision.receipt.decision_key == key
        && proposal.decision_key.as_string() == key
        && strategy_origin(core, order, proposal)
        && approved_order(core, order, approved)
        && decision.payload_digest == approved.logical_payload_digest
        && proposal.actions.iter().enumerate().any(|(index, action)| {
            let (venue, instrument, product, side) = match action {
                Action::PlaceNative {
                    venue,
                    instrument,
                    product,
                    side,
                    ..
                }
                | Action::PlaceIoc {
                    venue,
                    instrument,
                    product,
                    side,
                    ..
                } => (venue, instrument, product, *side),
                Action::BuyFakBudget {
                    venue,
                    instrument,
                    product,
                    ..
                } => (venue, instrument, product, Side::Buy),
                _ => return false,
            };
            venue == &order.venue
                && instrument == &order.instrument
                && product == &order.product
                && side == order.side
                && LogicalOrderId::derive(
                    &proposal.decision_key,
                    ActionIndex(index as u16),
                    venue,
                    instrument,
                    side,
                ) == order.id
        })
}

fn managed_native(core: &EconomicCore, order: &OrderEntry) -> bool {
    order.is_open()
        && order.native_order.is_some()
        && core
            .capital
            .order_owner(&order.id)
            .is_some_and(|owner| owner.strategy == order.strategy)
}

enum Attempt<'a> {
    Operator(&'a str, &'a Json),
    Strategy(SendAttemptId),
}

// Cold join, once per recovery. Preserve every command receipt while counting
// only the current operator scope of each personal DESK order. A later strategy
// decision can supersede an operator attempt, or the reverse.
fn bound_cancellations(
    core: &EconomicCore,
    records: Option<&Records>,
    missing: &mut BTreeSet<LogicalOrderId>,
    managed: &mut BTreeMap<LogicalOrderId, u64>,
) -> Option<usize> {
    let scopes = records.map_or(0, |r| {
        r.values.keys().filter(|s| s.starts_with(CANCEL_SCOPE)).count()
    });
    let mut attempts = BTreeMap::new();
    let mut operator_sequences = BTreeSet::new();
    for (command, receipt) in records.into_iter().flat_map(|r| r.receipts.iter()) {
        let scope = receipt.str_field("scope").ok()?;
        let Some(target) = scope.strip_prefix(CANCEL_SCOPE) else {
            continue;
        };
        let id = LogicalOrderId(Digest::parse_hex(target).ok()?);
        let seq = receipt.uint_field::<u64>("sequence").ok()?;
        if receipt.as_object()?.len() != 4 || !operator_sequences.insert(seq) {
            return None;
        }
        attempts.insert((seq, id), Attempt::Operator(command, receipt));
    }
    if !core.config.descriptor.mode.uses_native_venue() {
        return (scopes == 0 && attempts.is_empty() && core.cancel_refusals.is_empty()).then_some(0);
    }
    let targets: BTreeSet<_> = core
        .orders
        .values()
        .filter(|o| o.cancel_attempt.is_some())
        .map(|o| o.id)
        .collect();
    if targets.is_empty() && attempts.is_empty() && missing.is_empty() {
        return (scopes == 0 && core.cancel_refusals.is_empty()).then_some(0);
    }
    let needs_proof =
        |r: &ApprovedOrderRef| targets.contains(&r.logical_order_id) || missing.contains(&r.logical_order_id);
    let mut approvals = BTreeMap::new();
    for (name, record) in &core.personal_requests {
        let Some(approved) = record.approved.as_ref().filter(|r| needs_proof(r)) else {
            continue;
        };
        let id = approved.logical_order_id;
        let order = core.order(&id)?;
        let seq = core.personal_order_sequence(name)?;
        if order_origin(core, order)? != Origin::Personal
            || !approved_order(core, order, approved)
            || record.request.str_field("account_scope").ok()? != core.config.descriptor.account.as_str()
            || core.personal_order_id(record) != id
            || record.digest != approved.logical_payload_digest
            || approvals.insert(id, seq).is_some()
        {
            return None;
        }
    }
    for (key, decision) in &core.decisions {
        let receipt = &decision.receipt;
        if receipt.disposition != Disposition::Accepted {
            continue;
        }
        let Some(proposal) = decision.original_proposal.as_ref() else {
            continue;
        };
        let seq = receipt
            .accepted_cursor
            .checked_sub(receipt.order_refs.len() as u64)?;
        for approved in receipt.order_refs.iter().filter(|r| needs_proof(r)) {
            let id = approved.logical_order_id;
            let order = core.order(&id)?;
            if !strategy_approval(core, order, key, decision, approved)
                || approvals.insert(id, receipt.accepted_cursor).is_some()
            {
                return None;
            }
            if managed_native(core, order) {
                managed.insert(id, receipt.accepted_cursor);
            }
        }
        for action in &proposal.actions {
            let Action::Cancel {
                venue,
                instrument,
                target,
            } = action
            else {
                continue;
            };
            let order = core.order(target)?;
            if !strategy_origin(core, order, proposal)
                || venue != &order.venue
                || instrument != &order.instrument
                || operator_sequences.contains(&seq)
                || seq > core.seq
            {
                return None;
            }
            let attempt = crate::cancel::attempt_id(key, *target, order.auth_generation);
            if key.as_ref() != proposal.decision_key.as_string()
                || attempts
                    .insert((seq, *target), Attempt::Strategy(attempt))
                    .is_some()
            {
                return None;
            }
        }
    }
    missing.retain(|id| !approvals.contains_key(id));
    let mut latest = BTreeMap::new();
    let mut previous_operators = BTreeMap::new();
    let mut covered = BTreeSet::new();
    let mut distinct = BTreeMap::new();
    let mut desk = 0;
    for ((seq, id), source) in attempts {
        if *approvals.get(&id)? >= seq {
            return None;
        }
        let attempt = match source {
            Attempt::Strategy(attempt) => attempt,
            Attempt::Operator(command, receipt) => {
                let previous = previous_operators
                    .get(&id)
                    .copied()
                    .unwrap_or_else(|| Digest::of_json(&Json::Null));
                let binding = operator_binding(core, command, receipt, latest.get(&id).copied(), previous)?;
                let scope = receipt.str_field("scope").ok()?;
                let current = records?.values.get(scope)?;
                let head = current.uint_field::<u64>("sequence").ok()?;
                if current.as_object()?.len() != 2 || seq > head {
                    return None;
                }
                previous_operators.insert(
                    id,
                    Digest::of_json(
                        &Json::object()
                            .set("sequence", Json::int(seq as i64))
                            .set("value", receipt.get("after")?.clone()),
                    ),
                );
                if seq == head {
                    if current.get("value")? != receipt.get("after")? || !covered.insert(id) {
                        return None;
                    }
                    desk += usize::from(binding.desk);
                }
                binding.attempt
            }
        };
        if distinct.insert(attempt, id).is_some() {
            return None;
        }
        latest.insert(id, attempt);
    }
    (covered.len() == scopes
        && latest.len() == targets.len()
        && core.cancel_refusals.authorized(&distinct)
        && targets
            .iter()
            .all(|id| latest.get(id).copied() == core.order(id).and_then(|o| o.cancel_attempt)))
    .then_some(desk)
}

pub(super) fn restore(core: &mut EconomicCore, row: Option<&Json>) -> Result<()> {
    let mut records = row.map(|v| Records::read(v, core.seq)).transpose()?;
    let mut missing = BTreeSet::new();
    if core.config.descriptor.mode.uses_native_venue() {
        missing.extend(core.active_orders().filter(|o| o.is_open()).map(|o| o.id));
    }
    let mut managed = BTreeMap::new();
    let bound = bound_cancellations(core, records.as_ref(), &mut missing, &mut managed);
    if let Some(state) = records.as_mut() {
        state.unproven_cancellations = bound != Some(state.desk.cancels);
        if state.unproven_cancellations && !core.cancel_refusals.is_empty() {
            return Err(invalid_cancel());
        }
        state.desk.invalid_binding =
            state.unproven_cancellations || state.bound_policy_receipts() != Some(true);
    } else if bound.is_none() {
        return Err(invalid_cancel());
    }
    core.orders.changes.unproven_cancel_origins = missing;
    core.orders.changes.managed_approvals = managed;
    core.risk_records = records.map(Box::new);
    Ok(())
}

fn loss_scope(scope: &str) -> bool {
    scope == "loss/account" || scope.strip_prefix("loss/strategy:")
        .is_some_and(|id| StrategyId::new(id).is_ok())
}

// Initial policy seeds have no reading. Only a later valued record can
// replace them. A latched breach survives a healthy subsequent reading.
fn valued_loss(value: &Json) -> Option<bool> {
    let reading = value.get("reading")?;
    let daily = value.config_str("daily_loss").ok()?.map(Cash::parse).transpose().ok()?;
    let drawdown = value.config_integer_in("drawdown_bps", 1, 10000).ok()?;
    if value.get("trigger").is_some() || reading.bool_field("currently_over") != Ok(false)
        || daily.is_some_and(|d| !d.is_positive())
        || value.bool_field("explicit").is_err()
        || value.int_field("start_ns").ok()? > value.int_field("time_ns").ok()?
        || value.int_field("time_ns").ok()? > reading.int_field("at_ns").ok()?
    {
        return None;
    }
    let amount = |row: &Json, key: &str| Cash::parse(row.str_field(key).ok()?).ok();
    amount(value, "day_open")?;
    amount(value, "flow")?;
    amount(reading, "equity")?;
    amount(reading, "unit_nav")?;
    if !amount(value, "units")?.is_positive() || !amount(value, "high_water")?.is_positive()
        || amount(reading, "net_daily_loss")?.is_negative() || reading.int_field("drawdown_bps").ok()? < 0
    {
        return None;
    }
    Some(daily.is_some() || drawdown.is_some())
}

// Only a validated position restriction or its explicit resolution is
// narrower than the entire desk. Unrecognized evidence still blocks.
pub(super) fn local_claim_positions(value: &Json) -> Option<&[Json]> {
    let rows = value.get("positions")?.as_array()?;
    if value.as_object()?.len() != 3 || value.bool_field("shared_conflict") != Ok(false)
        || rows.iter().any(|row| row.as_str().is_none_or(|id| InstrumentId::new(id).is_err()))
    {
        return None;
    }
    match (value.str_field("reason").ok()?, rows.is_empty()) {
        ("HISTORY_RECHECK_MATCHED", true)
        | ("HISTORY_POSITION_INVALID" | "HISTORY_POSITION_CONFLICT" | "HISTORY_PRICE_MISMATCH", false) => Some(rows),
        _ => None,
    }
}

impl DeskEvidence {
    fn update(&mut self, scope: &str, value: &Json, add: bool) {
        let counter = if scope.starts_with(CANCEL_SCOPE) {
            if value.str_field("strategy") != Ok(crate::capital::DESK) {return;}
            &mut self.cancels
        } else if scope == "valuation-complete"
            || (scope == "polymarket-history" && local_claim_positions(value).is_some()) {
            return;
        } else {
            match loss_scope(scope).then(|| valued_loss(value)).flatten() {
                Some(true) => &mut self.policies,
                Some(false) => return,
                None => &mut self.blocked,
            }
        };
        if add { *counter += 1; } else { *counter -= 1; }
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct Records {
    desk: DeskEvidence,
    // Derived only. An inconsistent operator history cannot authorize a retry.
    unproven_cancellations: bool,
    pub(super) pnl_cut: u64,
    values: BTreeMap<String, Json>,
    receipts: BTreeMap<String, Json>,
}
#[test]
fn local_exit_receipts_require_the_latest_bound_command() {
    let mut r = Records::default();
    let scope = format!("manual-reducing-{}", Digest::of(b"contract").hex());
    let row = |state| Json::object()
        .set("contract", Json::str("contract")).set("strategy", Json::str("A"))
        .set("venue", Json::str("sim")).set("instrument", Json::str("instrument"))
        .set("product", Json::str("SPOT")).set("started_ns", Json::int(1))
        .set("state", Json::str(state));
    let receipt = |i, state| Json::object().set("scope", Json::str(&scope))
        .set("sequence", Json::int(i)).set("after", row(state))
        .set("request", Json::str(Digest::of(b"request").hex()));
    r.values.insert(scope.clone(), Json::object().set("sequence", Json::int(3))
        .set("value", row("DRAINING")));
    let operator = |id| format!("operator-{id:032x}");
    r.receipts.insert(operator(1), receipt(1, "REDUCING"));
    assert_eq!(r.bound_policy_receipts(), None);
    r.receipts.insert(operator(2), receipt(3, "DRAINING"));
    assert_eq!(r.bound_policy_receipts(), Some(true));
    r.receipts.insert(operator(3), receipt(2, "REDUCING"));
    assert_eq!(r.bound_policy_receipts(), None);
    r.receipts.remove(&operator(3));
    r.receipts.insert(operator(2), receipt(3, "REDUCING"));
    assert_eq!(r.bound_policy_receipts(), None);
    r.receipts.remove(&operator(2));
    r.receipts.insert("foreign".into(), receipt(3, "DRAINING"));
    assert_eq!(r.bound_policy_receipts(), None);
}

fn exit_tag(id: &str, owner: &str, generation: u64) -> String {
    Digest::of_json(&Json::array(vec![Json::str(id), Json::str(owner),
        Json::int(generation as i64)])).hex()
}

fn recorded_exit_tag(value: &Json) -> Option<String> {
    let id = value.str_field("contract").ok()?;
    if value.get("generation").is_none() {
        return Some(Digest::of(id.as_bytes()).hex());
    }
    let generation = value.uint_field::<u64>("generation").ok()?;
    let owner = value.str_field("strategy").ok()?;
    (generation > 0).then(|| exit_tag(id, owner, generation))
}

impl Records {
    pub(super) fn snapshot(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-risk-state/1"))
            .set("pnl_cut", Json::int(self.pnl_cut as i64))
            .set("values", Json::Object(self.values.clone()))
            .set("receipts", Json::Object(self.receipts.clone()))
    }
    fn read(v: &Json, seq: u64) -> Result<Self> {
        if v.str_field("schema")? != "myrmeon-risk-state/1" {
            return Err(EconError::Unsupported("risk snapshot version"));
        }
        let read = |field: &str| {
            v.get(field)
                .and_then(Json::as_object)
                .cloned()
                .ok_or(EconError::InvalidJson("risk snapshot map".into()))
        };
        let pnl_cut = v.uint_field::<u64>("pnl_cut")?;
        if pnl_cut > seq {
            return Err(EconError::InvalidJson(
                "risk valuation ahead of checkpoint".into(),
            ));
        }
        let mut state = Self {
            desk: DeskEvidence::default(),
            unproven_cancellations: false,
            pnl_cut,
            values: read("values")?,
            receipts: read("receipts")?,
        };
        for row in state.values.values().chain(state.receipts.values()) {
            let sequence = row.uint_field::<u64>("sequence")?;
            if sequence == 0 || sequence > seq {
                return Err(EconError::InvalidJson("invalid risk cursor".into()));
            }
        }
        for (scope, row) in &state.values {
            state.desk.update(scope, row.get("value").unwrap_or(&Json::Null), true);
        }
        Ok(state)
    }

    fn bound_policy_receipts(&self) -> Option<bool> {
        let mut latest_exits = BTreeSet::new();
        let mut earlier_exits = BTreeSet::new();
        for (command, receipt) in &self.receipts {
            let scope = receipt.str_field("scope").ok()?;
            if scope.starts_with(CANCEL_SCOPE) {continue;}
            let after = receipt.get("after")?;
            let current = self.values.get(scope)?;
            let seq = receipt.uint_field::<u64>("sequence").ok()?;
            let latest = current.uint_field::<u64>("sequence").ok()?;
            if receipt.as_object()?.len() != 4 || current.as_object()?.len() != 2 || seq > latest {
                return None;
            }
            if let Some(tag) = scope.strip_prefix("manual-reducing-") {
                let key = command.strip_prefix("operator-")?;
                let value = current.get("value")?;
                if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit())
                    || Digest::parse_hex(receipt.str_field("request").ok()?).is_err()
                    || recorded_exit_tag(after)? != tag
                { return None; }
                if seq == latest {
                    if after != value || !latest_exits.insert(scope) { return None; }
                } else {
                    // A single REDUCING can be superseded by DRAINING.
                    if !earlier_exits.insert(scope) || after.str_field("state").ok()? != "REDUCING"
                        || value.str_field("state").ok()? != "DRAINING"
                        || after.as_object()?.len() != 7 + usize::from(after.get("generation").is_some())
                        || after.get("generation") != value.get("generation")
                        || after.int_field("started_ns").ok()? <= 0
                        || ["contract", "strategy", "venue", "product", "instrument"].iter()
                            .any(|k| after.get(k) != value.get(k))
                    { return None; }
                }
                continue;
            }
            if loss_scope(scope) {
                // Risk control commands have their own durable receipts. They
                // cannot stand in for an OMS cancellation, even on retry.
                if command.is_empty() || Digest::parse_hex(receipt.str_field("request").ok()?).is_err()
                    || after.as_object().is_none() || seq == latest && current.get("value")? != after
                { return None; }
                continue;
            }
            return None;
        }
        if self.values.keys().any(|key| key.starts_with("manual-reducing-")
            && !latest_exits.contains(key.as_str())) { return None; }
        Some(true)
    }

    fn install(&mut self, row: &Json, seq: u64, binding: Option<OperatorBinding>) -> Result<()> {
        let scope = row.str_field("scope")?;
        let prev = self.values.get(scope).unwrap_or(&Json::Null);
        let after = row
            .get("after")
            .filter(|v| v.as_object().is_some())
            .ok_or(EconError::InvalidJson("risk after".into()))?;
        if scope.is_empty()
            || scope.starts_with(CANCEL_SCOPE) != binding.is_some()
            || binding.is_none() && after.get("operator_binding").is_some()
            || row.str_field("schema")? != "myrmeon-risk-change/1"
            || row.str_field("before")? != Digest::of_json(prev).hex()
            || row.uint_field::<u64>("sequence")? != seq
            || row.str_field("actor")?.is_empty()
            || row.str_field("reason")?.is_empty()
        {
            return Err(EconError::Conflict {
                what: "risk scope, version or actor",
            });
        }
        if let Some(id) = row.config_str("command_id")? {
            if id.is_empty() || self.receipts.contains_key(id) {
                return Err(EconError::Conflict {
                    what: "duplicate risk command",
                });
            }
            self.receipts.insert(
                id.into(),
                Json::object()
                    .set("sequence", Json::int(seq as i64))
                    .set("request", Json::str(row.str_field("request")?))
                    .set("scope", Json::str(scope))
                    .set("after", after.clone()),
            );
        }
        if scope == "valuation-complete" && row.get("command_id").is_some() {
            self.desk.invalid_binding = true;
        }
        if let Some(old) = self.values.get(scope) {
            self.desk.update(scope, old.get("value").unwrap_or(&Json::Null), false);
        }
        self.desk.update(scope, after, true);
        self.values.insert(
            scope.into(),
            Json::object()
                .set("sequence", Json::int(seq as i64))
                .set("value", after.clone()),
        );
        if scope.starts_with("manual-reducing-") && self.bound_policy_receipts() != Some(true) {
            self.desk.invalid_binding = true;
        }
        Ok(())
    }
}

impl EconomicCore {
    // A client name cannot stand in for a particular historical approval.
    // This cold check neither proves nor changes cancellation authority.
    pub(super) fn spot_placement_origin(&self, order: &OrderEntry) -> bool {
        match order_origin(self, order) {
            Some(Origin::Personal) => {
                let mut refs = self.personal_requests.values().filter_map(|r| r.approved.as_ref())
                    .filter(|r| r.logical_order_id == order.id);
                refs.next().is_some_and(|r| approved_order(self, order, r)) && refs.next().is_none()
            }
            Some(Origin::Strategy) => self.unique_strategy_approval(order).is_some(),
            None => false,
        }
    }

    fn unique_strategy_approval(&self, order: &OrderEntry) -> Option<u64> {
        let mut found = None;
        for (key, decision) in &self.decisions {
            for approved in &decision.receipt.order_refs {
                if approved.logical_order_id == order.id {
                    if found.is_some() || !strategy_approval(self, order, key, decision, approved) {
                        return None;
                    }
                    found = Some(decision.receipt.accepted_cursor);
                }
            }
        }
        found
    }

    /// A selected terminal order no longer has a cancellation cursor. Rejoin
    /// its unique retained admission for read-only history, never for dispatch.
    pub fn terminal_contract_approval(&self, id: &LogicalOrderId) -> Option<u64> {
        let order = self.order(id)?;
        let bound = self.capital.order_owner(id)?;
        if !order.state.is_terminal() || order.native_order.is_none()
            || bound.strategy != order.strategy || bound.execution_id.is_some()
            || order.venue_order_id.as_deref().is_some_and(|native| native.trim().is_empty()
                || self.venue_index.get(&self.venue_order_key(&order.instrument, native)) != Some(id))
        {
            return None;
        }
        self.unique_strategy_approval(order).filter(|cursor| *cursor > 0 && *cursor <= self.seq)
    }

    pub(super) fn operator_cancel_key_used(&self, key: &str, target: &LogicalOrderId) -> bool {
        self.risk_receipt(key).is_some_and(|r| {
            r.str_field("scope").is_ok_and(|scope| scope == format!("{CANCEL_SCOPE}{}", target.hex()))
        })
    }

    pub(super) fn index_replayed_approval(&mut self, order: &OrderEntry, key: &str) {
        if !self.config.descriptor.mode.uses_native_venue() {
            return;
        }
        let proof = self.decisions.get(key).and_then(|decision| {
            let mut refs = decision
                .receipt
                .order_refs
                .iter()
                .filter(|r| r.logical_order_id == order.id);
            let approved = refs.next()?;
            (refs.next().is_none() && strategy_approval(self, order, key, decision, approved))
                .then_some(decision.receipt.accepted_cursor)
        });
        if let Some(cursor) = proof {
            if managed_native(self, order) {
                self.orders.changes.managed_approvals.insert(order.id, cursor);
            }
        } else {
            self.orders.changes.unproven_cancel_origins.insert(order.id);
        }
    }

    // A strategy can queue a DELETE before its intent reaches the durable
    // prefix. Only a proven personal origin has a separate durable barrier.
    fn cancel_history_kind(&self, order: &OrderEntry) -> Option<CancelHistory> {
        if !self.config.descriptor.mode.uses_native_venue() || !order.is_open() {
            return None;
        }
        let terms = order.native_order.as_ref()?;
        let tif = terms.time_in_force.as_deref();
        let kind = match (order.venue.as_str(), order.product, terms.order_type.as_str()) {
            ("binance", Product::Spot, "LIMIT") if tif == Some("GTC") => CancelHistory::Spot,
            ("binance", Product::Spot, "LIMIT_MAKER" | "STOP_LOSS" | "STOP_LOSS_LIMIT"
                | "TAKE_PROFIT" | "TAKE_PROFIT_LIMIT" | "OCO" | "OTO" | "OTOCO") => CancelHistory::Native,
            ("binance", Product::Perpetual, "LIMIT")
                if matches!(tif, Some("GTC" | "GTD" | "GTX" | "RPI")) => CancelHistory::Native,
            ("binance", Product::Perpetual, "STOP" | "STOP_MARKET" | "TAKE_PROFIT"
                | "TAKE_PROFIT_MARKET" | "TRAILING_STOP_MARKET") => CancelHistory::Native,
            ("polymarket", Product::PredictionClaim, "GTC" | "GTD") => CancelHistory::Native,
            _ => return None,
        };
        (!matches!(order_origin(self, order), Some(Origin::Personal))).then_some(kind)
    }

    pub(super) fn fence_unclosed_cancels(&mut self, epoch: u64) {
        if self.seq == 0 || !self.config.descriptor.mode.uses_native_venue()
            || (self.at_shutdown_boundary() && self.stream_epoch.checked_add(1) == Some(epoch))
        {
            return;
        }
        // Preserve older gaps. One list or conditional parent owns the
        // cancellation even if a venue later assigns multiple child IDs.
        let ids: Vec<_> = self.active_orders()
            .filter(|order| self.cancel_history_kind(order).is_some())
            .map(|order| order.id)
            .collect();
        self.orders.changes.uncertain_cancel_tails.extend(ids);
    }

    fn cancel_history(&self) -> Option<CancelHistory> {
        if self.stream_epoch <= 1 || !self.config.descriptor.mode.uses_native_venue() {
            return None;
        }
        let mut result = None;
        for order in self.active_orders() {
            match self.cancel_history_kind(order) {
                Some(CancelHistory::Native) => return Some(CancelHistory::Native),
                Some(CancelHistory::Spot) => result = Some(CancelHistory::Spot),
                None => {}
            }
        }
        result
    }

    pub(super) fn write_cancel_history(&self, mut body: Json, schema: &'static str) -> (Json, &'static str) {
        let Some(kind) = self.cancel_history() else { return (body, schema) };
        let entries = Json::array(self.orders.changes.uncertain_cancel_tails.iter()
            .map(|id| Json::str(id.hex())).collect());
        body = body.set(kind.field(), entries);
        if kind == CancelHistory::Native {
            (body.set("cancel_history_base_schema", Json::str(schema)), CANCEL_HISTORY_SCHEMA)
        } else {
            (body, schema)
        }
    }

    pub(super) fn restore_uncertain_cancels(&mut self, state: &Json) -> Result<()> {
        // An explicit empty set proves a clean chain. A legacy image without
        // coverage for every active type requires replay of the original events.
        let kind = self.cancel_history();
        for candidate in [CancelHistory::Spot, CancelHistory::Native] {
            let value = state.get(candidate.field());
            if (kind == Some(candidate)) != value.is_some() {
                return Err(EconError::Conflict { what: "native cancellation history requires verified replay" });
            }
            let Some(value) = value else { continue };
            for row in value.as_array().ok_or_else(invalid_cancel)? {
                let id = LogicalOrderId(Digest::parse_hex(row.as_str().ok_or_else(invalid_cancel)?)?);
                if self.order(&id).and_then(|order| self.cancel_history_kind(order)).is_none()
                    || !self.orders.changes.uncertain_cancel_tails.insert(id)
                {
                    return Err(invalid_cancel());
                }
            }
        }
        Ok(())
    }

    /// An OPEN status cannot resolve a possibly delivered DELETE.
    pub fn cancel_tail_uncertain(&self, id: &LogicalOrderId) -> bool {
        self.orders.changes.uncertain_cancel_tails.contains(id)
    }

    /// Read-only audit of the latest operator attempt on a settled cancellation.
    /// A lost reply can leave only the writer start. The caller must independently
    /// prove the terminal at the venue. This never permits a retry.
    pub fn terminal_operator_cancel_sequence(&self, id: &LogicalOrderId) -> Option<u64> {
        use crate::event::TransportKind::{CancelHandedOff, CancelPossiblySent, CancelWriterStarted};
        let order = self.order(id)?;
        let attempt = order.cancel_attempt?;
        // Replay validates the binding as it installs each attempt. Image restore
        // validates the whole chain once and marks incomplete joins unproven.
        let records = self.risk_records.as_ref()?;
        if records.unproven_cancellations
            || order.state != OrderState::Canceled
            || !matches!(order.cancel_transport, Some(CancelWriterStarted | CancelHandedOff | CancelPossiblySent))
            || order.terminal_cumulative_qty != Some(order.filled_qty)
            || !order.reserved_cash.is_zero()
            || !order.reserved_qty.is_zero()
            || !order.reserved_fee.is_zero()
        {
            return None;
        }
        let scope = format!("{CANCEL_SCOPE}{}", id.hex());
        let head = self.risk_record(&scope)?;
        let sequence = head.uint_field::<u64>("sequence").ok()?;
        let value = head.get("value")?;
        let identity = value.get("operator_binding")?;
        let receipt = self.risk_receipt(identity.str_field("command_id").ok()?)?;
        (sequence > 0
            && sequence <= self.seq
            && receipt.uint_field::<u64>("sequence").ok()? == sequence
            && receipt.str_field("scope").ok()? == scope
            && receipt.get("after")? == value
            && value.str_field("attempt").ok()? == attempt.hex()
            && identity.str_field("venue_order_id").ok()? == order.venue_order_id.as_deref()?)
        .then_some(sequence)
    }

    /// Original accepted decision cursor for a mapped, open native managed
    /// order. The caller still checks current state and cancellation authority.
    pub fn confirmed_order_approval(&self, id: &LogicalOrderId) -> Option<u64> {
        let cursor = *self.orders.changes.managed_approvals.get(id)?;
        let order = self.order(id)?;
        let native = order.venue_order_id.as_deref()?;
        (cursor > 0
            && cursor <= self.seq
            && !native.trim().is_empty()
            && !self.orders.changes.unproven_cancel_origins.contains(id)
            && !self
                .risk_records
                .as_ref()
                .is_some_and(|r| r.unproven_cancellations)
            && managed_native(self, order)
            && order_origin(self, order) == Some(Origin::Strategy)
            && self
                .venue_index
                .get(&self.venue_order_key(&order.instrument, native))
                == Some(id))
        .then_some(cursor)
    }

    pub fn active_orders(&self) -> impl Iterator<Item = &OrderEntry> {
        self.orders.obligations()
    }
    /// Local orders that still require recovery observation, in logical ID order.
    /// Includes open orders, incomplete terminal fills, pending fills and any
    /// residual cash, quantity or fee hold, plus unresolved terminal disputes.
    /// Settled history is never scanned.
    pub fn recovery_obligations(&self) -> impl Iterator<Item = &OrderEntry> {
        let pending = self.pending_fills.values().map(|(id, _, _)| *id)
            .chain(self.paper_fees.pending_orders())
            .chain(self.account_observations.terminal_disputes.keys().copied()).collect();
        self.orders.recovery_orders(pending)
    }
    pub fn pending_installations(&self) -> usize {
        self.pending_installs.len()
    }
    /// Unposted reports retain native identity even before they own a lot.
    /// Use only to block competing recovery claims, never to infer payment.
    pub fn pending_execution_claims(&self) -> impl Iterator<Item = &crate::event::VenueReport> {
        self.pending_fills.values().map(|(_, report, _)| report)
    }

    pub fn pending_fill_count(&self) -> usize {
        self.pending_fills.len()
    }
    /// Only the in-memory correction batch produced after durable replay.
    pub fn correction_owners(&self) -> impl Iterator<Item = Option<&StrategyId>> {
        self.outbox
            .iter()
            .filter(|e| e.event_type == DomainEventType::FillApplied)
            .map(|e| {
                e.order_ref
                    .as_ref()
                    .and_then(|id| self.order(id))
                    .map(|o| &o.strategy)
            })
    }
    pub fn pnl_cut(&self) -> u64 {
        self.risk_records.as_ref().map_or(0, |r| r.pnl_cut)
    }
    pub fn evidence_sequence(&self) -> u64 {
        self.evidence_sequence
    }
    pub fn risk_states(&self) -> impl Iterator<Item = (&str, &Json)> {
        self.risk_records
            .iter()
            .flat_map(|r| r.values.iter().map(|(s, v)| (s.as_str(), v)))
    }
    // Installation/replay bind each distinct scope to its exact OMS attempt.
    // Restore verifies that same join before this constant-time coverage check.
    pub(super) fn desk_risk_clear(&self) -> bool {
        self.desk_risk_for(None)
    }

    // Admission and replay use the same original decision identity. A local
    // exit journal is not a loss policy or an account-wide risk veto. Count
    // only verified records, so a stray child or unrecognized row still blocks.
    pub(super) fn desk_placement_clear(&self, owner: &StrategyId, decision: &str, reducing: bool) -> bool {
        self.desk_risk_for(Some((owner, decision, reducing)))
    }

    /// A legacy exit remains writable only within its original activation
    /// window. The scope, attempt and group must switch generations together.
    pub fn contract_exit_key(&self, owner: &StrategyId, base: &str) -> String {
        let Some(c) = self.capital.contract(owner) else { return base.to_owned() };
        let old = Digest::of(c.contract_id.as_bytes()).hex();
        let legacy = self.risk_record(&format!("manual-reducing-{old}"))
            .and_then(|row| row.uint_field::<u64>("sequence").ok())
            .zip(self.capital.activations.get(owner).and_then(|m| m.last_key_value()))
            .is_some_and(|(seq, (start, _))| seq > *start);
        let tag = if legacy { old } else { exit_tag(&c.contract_id, owner.as_str(), c.generation) };
        format!("{base}-{tag}")
    }

    fn local_exit_records(&self, r: &Records, placement: Option<(&StrategyId, &str, bool)>) -> Option<usize> {
        let domain = &self.config.descriptor;
        let mut count = 0;
        for (key, row) in r.values.range("manual-reducing-".to_owned()..)
            .take_while(|(key, _)| key.starts_with("manual-reducing-"))
        {
            let value = row.get("value")?;
            let id = value.str_field("contract").ok()?;
            let tag = recorded_exit_tag(value)?;
            let strategy = StrategyId::new(value.str_field("strategy").ok()?).ok()?;
            let state = value.str_field("state").ok()?;
            let symbol = InstrumentId::new(value.str_field("instrument").ok()?).ok()?;
            if id.is_empty() || self.capital.contract_books.get(id) != Some(&strategy)
                || key.strip_prefix("manual-reducing-")? != tag
                || value.str_field("product").ok()? != domain.product.as_str()
                || value.str_field("venue").ok()? != domain.venue.as_str()
                || value.int_field("started_ns").ok()? <= 0
                || !matches!(state, "REDUCING" | "DRAINING")
                || value.config_fields("reduction", &["contract", "generation", "strategy", "venue", "instrument",
                    "product", "started_ns", "state", "protection_orders"]).is_err()
            { return None; }
            // ID reuse is legal. Join the command to the activation in force
            // at its journal sequence, including for pre-generation receipts.
            let contract = self.capital.contract(&strategy)?;
            let book = self.capital.allocation_for_strategy(&strategy)?;
            let closed = book.revolving.as_ref()?.closed_contract_generation;
            let history = self.capital.activations.get(&strategy)?;
            let seq = row.uint_field::<u64>("sequence").ok()?;
            let (start, command) = history.range(..seq).next_back()?;
            let activation = &self.capital.receipt(command)?.effect;
            let generation = activation.uint_field::<u64>("contract_generation").ok()?;
            let [original] = activation.get("affected_allocations")?.as_array()?.as_slice() else { return None; };
            let current = generation == contract.generation;
            if *start == 0 || generation == 0 || generation > contract.generation
                || activation.str_field("contract_id").ok()? != id
                || original.str_field("strategy_id").ok()? != strategy.as_str()
                || original.str_field("allocation_id").ok()? != book.allocation_id
                || original.str_field("task_id").ok()? != book.task_id
                || original.str_field("instrument").ok()? != symbol.as_str()
                || value.get("generation").is_some() && value.uint_field::<u64>("generation").ok()? != generation
                || current != (history.last_key_value()?.0 == start)
                || current && (contract.contract_id != id
                    || contract.definition.str_field("instrument").ok()? != symbol.as_str()
                    || key != &self.contract_exit_key(&strategy, "manual-reducing")
                    || state == "DRAINING" && contract.definition.get("manual_exit").is_none())
                || (!current || placement.is_none()) && closed < generation
            { return None; }
            let own = placement.filter(|(owner, _, _)| current && *owner == &strategy);
            if own.is_some_and(|(_, _, reducing)| !reducing) { return None; }
            let child_in_window = |child: &Json| {
                child.uint_field::<u64>("sequence").is_ok_and(|child_seq|
                    child_seq > seq && history.range(..child_seq).next_back().is_some_and(|(s, _)| s == start))
            };
            count += 1;
            if state != "DRAINING" { continue; }
            let attempt = r.values.get(&format!("manual-exit-attempts-{tag}"));
            if let Some(a) = attempt {
                let v = a.get("value")?;
                let k = v.str_field("decision").ok()?;
                if v.as_object()?.len() != 3 || v.int_field("count").ok()? <= 0
                    || v.int_field("last_ns").ok()? <= 0 || Digest::parse_hex(k).is_err()
                    || !child_in_window(a) || own.is_some_and(|(_, decision, _)| k != decision)
                { return None; }
                count += 1;
            } else if own.is_some() { return None; }
            if let Some(g) = r.values.get(&format!("operator-exit-group-{tag}")) {
                let v = g.get("value")?;
                let snap = v.get("snapshot")?;
                let identity = Digest::of_json(&Json::object()
                    .set("drain", row.clone()).set("owner", Json::str(strategy.as_str()))
                    .set("account", Json::str(domain.account.as_str())));
                let order = LogicalOrderId(Digest::parse_hex(v.str_field("order").ok()?).ok()?);
                let bound = self.capital.order_owner(&order)?;
                if attempt.is_none() || !child_in_window(g) || v.as_object()?.len() != 3
                    || bound.strategy != strategy || bound.contract_id != id || bound.generation != generation
                    || bound.allocation_id != book.allocation_id
                    || v.str_field("digest").ok()? != Digest::of_json(snap).hex()
                    || snap.str_field("schema").ok()? != "myrmeon-local-exit/1"
                    || snap.str_field("identity").ok()? != identity.hex()
                    || snap.str_field("instrument").ok()? != symbol.as_str()
                    || snap.str_field("product").ok()? != domain.product.as_str()
                    || snap.str_field("venue").ok()? != domain.venue.as_str()
                    || snap.str_field("link").ok()? != "OTO_STOP"
                    || (placement.is_none() || !current) && snap.get("pending")? != &Json::Null
                { return None; }
                count += 1;
            }
        }
        Some(count)
    }

    fn desk_risk_for(&self, placement: Option<(&StrategyId, &str, bool)>) -> bool {
        let index = &self.orders.changes;
        let attempts = index.desk_cancel_attempts;
        if attempts != index.desk_cancel_settled { return false; }
        let Some(r) = &self.risk_records else { return attempts == 0; };
        if r.desk.invalid_binding || r.desk.cancels != attempts { return false; }
        if r.desk.blocked > 0 && self.local_exit_records(r, placement) != Some(r.desk.blocked) {
            return false;
        }
        // Statistics alone do not publish completion markers. An enabled
        // policy needs a complete valuation of the latest economic event.
        let Some(marker) = r.values.get("valuation-complete") else {
            return r.desk.policies == 0 || r.pnl_cut == 0;
        };
        let Some(value) = marker.get("value") else { return false; };
        if value.as_object().is_none_or(|row| row.len() != 1) { return false; }
        let Ok(cut) = value.uint_field::<u64>("cut") else { return false; };
        cut > 0 && cut <= r.pnl_cut && marker.uint_field::<u64>("sequence").is_ok_and(|seq| seq > cut)
            && (r.desk.policies == 0 || cut == r.pnl_cut)
    }
    pub fn risk_record(&self, scope: &str) -> Option<&Json> {
        self.risk_records.as_ref()?.values.get(scope)
    }
    pub fn risk_receipt(&self, id: &str) -> Option<&Json> {
        self.risk_records.as_ref()?.receipts.get(id)
    }

    fn install_risk_record(&mut self, row: &Json, seq: u64, binding: Option<OperatorBinding>) -> Result<()> {
        if let Some(records) = &mut self.risk_records {
            return records.install(row, seq, binding);
        }
        let mut records = Box::<Records>::default();
        records.install(row, seq, binding)?;
        self.risk_records = Some(records);
        Ok(())
    }
    pub fn change_risk(
        &mut self,
        scope: &str,
        expected: u64,
        actor: &str,
        reason: &str,
        command: Option<(&str, Digest)>,
        after: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<u64> {
        if scope.starts_with(CANCEL_SCOPE) {
            return Err(EconError::Unsupported("use operator_cancel for cancellation"));
        }
        self.record_risk(scope, expected, actor, reason, command, after, logical, mono)
    }

    /// The operator cannot create placements or consume a Worker's decision cursor.
    /// One risk event binds the command receipt and OMS attempt for recovery.
    pub fn operator_cancel(
        &mut self, owner: &StrategyId, target: LogicalOrderId, generation: u64,
        fingerprint: Digest, command_id: &str, request: Digest, deadline: i64,
        logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<(u64, Option<crate::cancel::CancelIntent>)> {
        let scope = format!("{CANCEL_SCOPE}{}", target.hex());
        if self.risk_records.as_ref().is_some_and(|r| r.unproven_cancellations) {
            return Err(invalid_cancel());
        }
        if let Some(prior) = self.risk_receipt(command_id) {
            let record = prior.get("after").ok_or_else(invalid_cancel)?;
            if prior.str_field("scope")? != scope || prior.str_field("request")? != request.hex()
                || record.str_field("strategy")? != owner.as_str()
                || record.uint_field::<u64>("auth_generation")? != generation {
                return Err(EconError::Conflict { what: "operator command identity" });
            }
            return Ok((prior.uint_field("sequence")?, None));
        }
        let deny = || EconError::Unsupported("CANCEL_TARGET_UNAVAILABLE");
        let order = self.order(&target).ok_or_else(deny)?;
        if !matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
            || self.is_stopped() || generation != self.auth_generation()
            || order.auth_generation != generation || &order.strategy != owner
            || !order.is_open() || order.native_order.is_none()
            || order.venue_order_id.as_deref().is_none_or(str::is_empty)
            || self.cancel_tail_uncertain(&target)
            || !order.can_start_cancel_attempt()
            || deadline <= mono.ticks_ns || Digest::of_json(&order.to_state_json()) != fingerprint
        {
            return Err(deny());
        }
        let cancel = crate::cancel::CancelIntent::prepare_bound(&self.config, order, deadline,
            self.financial_revision.checked_add(1).ok_or(EconError::Overflow("cancel revision"))?,
            command_id, request, generation)?;
        let identity = operator_identity(self, order, command_id, request, order.cancel_attempt,
            Digest::of_json(self.risk_record(&scope).unwrap_or(&Json::Null)),
            self.seq.checked_add(1).ok_or(EconError::Overflow("risk sequence"))?)
            .ok_or_else(invalid_cancel)?;
        let after = cancel.record().set("operator_binding", identity);
        let expected = self.risk_record(&scope).map(|v| v.uint_field("sequence")).transpose()?.unwrap_or(0);
        let seq = self.record_risk(&scope, expected, "local-operator", "cancel selected order",
            Some((command_id, request)), after, logical, mono)?;
        let mut entry = self.orders.get_mut(&target).expect("validated operator target");
        crate::cancel::record_attempt(&mut entry, cancel.attempt())?;
        Ok((seq, Some(cancel)))
    }

    fn record_risk(
        &mut self, scope: &str, expected: u64, actor: &str, reason: &str,
        command: Option<(&str, Digest)>, after: Json, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<u64> {
        if self.timeline != logical.timeline_id {
            return Err(EconError::Conflict {
                what: "risk timeline",
            });
        }
        if let Some((id, digest)) = command {
            if let Some(receipt) = self.risk_receipt(id) {
                if receipt.str_field("request")? != digest.hex()
                    || receipt.str_field("scope")? != scope
                {
                    return Err(EconError::Conflict {
                        what: "risk command identity",
                    });
                }
                return receipt.uint_field("sequence");
            }
        }
        let prior = self.risk_record(scope);
        if prior
            .map(|v| v.uint_field::<u64>("sequence"))
            .transpose()?
            .unwrap_or(0)
            != expected
        {
            return Err(EconError::Conflict {
                what: "stale risk revision",
            });
        }
        let seq = self
            .seq
            .checked_add(1)
            .ok_or(EconError::Overflow("risk sequence"))?;
        let mut payload = Json::object()
            .set("schema", Json::str("myrmeon-risk-change/1"))
            .set("sequence", Json::int(seq as i64))
            .set("scope", Json::str(scope))
            .set("actor", Json::str(actor))
            .set("reason", Json::str(reason))
            .set(
                "before",
                Json::str(Digest::of_json(prior.unwrap_or(&Json::Null)).hex()),
            )
            .set("after", after);
        if let Some((id, digest)) = command {
            payload = payload
                .set("command_id", Json::str(id))
                .set("request", Json::str(digest.hex()));
        }
        let binding = if let Some(target) = scope.strip_prefix(CANCEL_SCOPE) {
            let id = LogicalOrderId(Digest::parse_hex(target)?);
            let order = self.order(&id).ok_or_else(invalid_cancel)?;
            Some(operator_binding(self, payload.str_field("command_id")?, &payload, order.cancel_attempt,
                Digest::of_json(prior.unwrap_or(&Json::Null)))
                .ok_or_else(invalid_cancel)?)
        } else {None};
        self.install_risk_record(&payload, seq, binding)?;
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::RiskProtectionChanged,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.emit(event);
        Ok(seq)
    }
    pub(super) fn replay_risk(&mut self, event: &DomainEvent) -> Result<()> {
        let scope = event.payload.str_field("scope")?;
        let mut binding = None;
        if let Some(id) = scope.strip_prefix(CANCEL_SCOPE) {
            let target = LogicalOrderId(Digest::parse_hex(id)?);
            let record = event.payload.get("after").ok_or(EconError::Unsupported("missing cancel binding"))?;
            let order = self.order(&target).ok_or_else(invalid_cancel)?;
            if !order.is_open() || !order.can_start_cancel_attempt() || self.is_stopped()
                || order.auth_generation != event.auth_generation
                || event.logical_time.timeline_id != self.timeline || event.provenance != "economic-core"
                || event.order_ref.is_some() || event.attempt_ref.is_some() || event.fill_ref.is_some()
                || event.strategy_instance.is_some() || event.financial_revision != self.financial_revision
                || event.payload.str_field("actor")? != "local-operator"
                || event.payload.str_field("reason")? != "cancel selected order"
                || record.int_field("deadline_mono_ns")? <= event.mono_time.ticks_ns
            {
                return Err(invalid_cancel());
            }
            let command = event.payload.str_field("command_id")?;
            binding = Some(operator_binding(self, command, &event.payload, order.cancel_attempt,
                Digest::of_json(self.risk_record(scope).unwrap_or(&Json::Null)))
                .ok_or_else(invalid_cancel)?);
        }
        self.install_risk_record(&event.payload, event.sequence, binding)?;
        if let Some(binding) = binding {
            let mut entry = self.orders.get_mut(&binding.id).expect("validated operator target");
            crate::cancel::record_attempt(&mut entry, binding.attempt)?;
        }
        Ok(())
    }
}
