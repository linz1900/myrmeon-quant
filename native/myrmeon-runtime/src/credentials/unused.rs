//! Recovery of an expired approval that never became an economic owner.
//! The catalogue, not a launcher sentinel or a PID, is authoritative.
use super::*;
use crate::recovery::RecoveryConfig;
use myrmeon_core::capital::{CapitalAction, CapitalCommand};
use myrmeon_core::event::{DecisionProposal, DecisionReceipt, Disposition, DomainEvent, DomainEventType};
use myrmeon_core::fixed::Cash;
use myrmeon_platform::pg::{self, PgConnection};
use std::time::Duration;

pub(super) fn unused(row: &Json, expected: i64, previous: &str) -> Result<()> {
    let slots = slot_list(row)?;
    if row.get("owner") != Some(&Json::Null)
        || !matches!(row.get("live_origin"), None | Some(Json::Null))
        || slots.len() != 1
        || slots[0].bool_field("used") != Ok(false)
        || slots[0].int_field("revision") != Ok(expected)
        || slots[0].str_field("approved_lane_sha256") != Ok(previous)
    {
        return Err(error("LIVE_OWNER_CHANGED_OR_RECOVERY_REQUIRED"));
    }
    Ok(())
}

// Only the historical one-sided postings belong to an expired single
// order. New transfers must never qualify by reusing an action name.
pub(super) fn legacy_refusal_event(event: &Json, domain: &Json) -> Result<CapitalCommand> {
    let fail = || error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
    fields(event, &["schema","account","venue","product","settlement_asset","authority_time_ms","command","effect"])?;
    if !matches!(event.str_field("schema")?, "myrmeon-capital-management/1" |
        "myrmeon-capital-management/2" | "myrmeon-capital-management/3")
        || ["account","venue","product"].iter().any(|key| event.str_field(key).ok().is_none()
            || event.str_field(key) != domain.str_field(key))
        || event.str_field("settlement_asset")?.is_empty() || event.int_field("authority_time_ms")? < 0
    {
        return Err(fail());
    }
    let raw = jsonutil::object(event,"command")?;
    if raw.get("principal_source").is_some() {
        return Err(fail());
    }
    let command = CapitalCommand::from_json(raw)?;
    let effect = jsonutil::object(event,"effect")?;
    let affected = jsonutil::array(effect,"affected_allocations")?;
    if command.to_json() != *raw || Cash::parse(effect.str_field("remaining_principal")?)?.is_negative() {
        return Err(fail());
    }
    match &command.action {
        CapitalAction::Authorize(grant) if grant.principal == "private-operator" => {
            fields(effect, &["remaining_principal","affected_allocations"])?;
            if !affected.is_empty() { return Err(fail()); }
        }
        CapitalAction::Allocate { allocation, task_id, .. } => {
            fields(effect, &["remaining_principal","affected_allocations"])?;
            let [row] = affected.as_slice() else { return Err(fail()); };
            raw.config_fields("historical allocation", &["grant_id","grant_generation","command_id","action",
                "task_id","allocation_id","strategy_id","amount","allow_additional_principal","pending_symbol"])?;
            if !allocation.amount.is_positive() || row.str_field("allocation_id")? != allocation.allocation_id
                || row.str_field("strategy_id")? != allocation.strategy.as_str() || row.str_field("task_id")? != task_id.as_str()
                || Cash::parse(row.str_field("principal")?)? != allocation.amount
            {
                return Err(fail());
            }
        }
        CapitalAction::ActivateContract { contract, .. } => {
            let [row] = affected.as_slice() else { return Err(fail()); };
            effect.config_fields("historical activation", &["contract_id","contract_generation","execution_id",
                "registered_claim","registered_symbol","remaining_principal","affected_allocations"])?;
            if contract.execution_id.is_none() || effect.str_field("contract_id")? != contract.contract_id
                || effect.str_field("execution_id").ok() != contract.execution_id.as_deref()
                || effect.uint_field::<u64>("contract_generation")? != contract.generation
                || row.str_field("allocation_id")? != contract.allocation_id
                || row.str_field("strategy_id")? != contract.strategy.as_str()
            {
                return Err(fail());
            }
        }
        _ => return Err(fail()),
    }
    for row in affected {
        row.config_fields("historical book", &["allocation_id","task_id","strategy_id","principal",
            "allow_additional_principal","retained_profit","reinvested_profit","profit_high_water","settlement_sequence",
            "principal_sources","profit_policy","instrument","unattributed_cost_cut"])?;
        if row.int_field("settlement_sequence")? != 0 || ["retained_profit","reinvested_profit","profit_high_water"]
            .iter().any(|key| row.str_field(key).and_then(Cash::parse) != Ok(Cash::ZERO))
        {
            return Err(fail());
        }
    }
    Ok(command)
}

enum History {
    Unused,
    Personal,
    Ticket(Digest),
}

// Reconstruct the original credential proof from the locked approved slot.
// No new lane or replacement credential can supply this proof.
pub(super) fn ticket_binding(row: &Json, revision: i64, digest: &str, account: &str) -> Result<Digest> {
    let owner = Digest::parse_hex(row.str_field("owner")?)?;
    let origin = Digest::parse_hex(row.str_field("live_origin")?)?;
    Ok(Digest::of_json(&Json::array(vec![
        Json::str(account), Json::int(revision), jsonutil::object(row,"binding")?.clone(),
        Json::str(owner.hex()), Json::str(digest), Json::str(origin.hex()),
    ])))
}

// A catalogue replacement must never rely on an event label alone. The
// journal envelope uses the economic risk domain, even for personal requests.
fn owner_event(service: &Json, row: &Json, i: usize, strategy: Option<&str>) -> Result<DomainEvent> {
    let fail = || error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
    let domain = jsonutil::object(service, "domain")?;
    let event = DomainEvent::from_json(row)?;
    if event.to_json() != *row || event.payload_digest != Digest::of_json(&event.payload)
        || event.domain_id.as_str() != domain.str_field("risk_domain")?
        || event.logical_run.as_str() != service.str_field("logical_run")?
        || event.logical_time.timeline_id.as_str() != service.str_field("timeline")?
        || event.sequence != (i+1) as u64 || event.stream_epoch != 1 || event.provenance != "economic-core"
        || event.order_ref.is_some() || event.attempt_ref.is_some() || event.fill_ref.is_some()
        || event.strategy_instance.as_ref().map(|id| id.as_str()) != strategy
    {
        return Err(fail());
    }
    Ok(event)
}

fn closed_stop(event: &DomainEvent) -> Result<()> {
    fields(&event.payload, &["reason", "auth_generation"])?;
    if event.event_type != DomainEventType::StopEffective
        || event.payload.str_field("reason")?.is_empty()
        || event.payload.uint_field::<u64>("auth_generation")? != event.auth_generation
    {
        return Err(error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED"));
    }
    Ok(())
}

// Only attest to a closed, non-economic history. Do not infer a new
// permission or parse the old service as a source of current trading terms.
pub(super) fn rejected_personal(service: &Json, rows: &[Json]) -> Result<()> {
    let fail = || error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
    let domain = jsonutil::object(service, "domain")?;
    let mut requests = std::collections::BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        let event = owner_event(service, row, i, None)?;
        if event.financial_revision != 0 || event.auth_generation != 1 {
            return Err(fail());
        }
        if i + 1 == rows.len() {
            closed_stop(&event)?;
            break;
        }
        let p = &event.payload;
        p.config_fields("personal refusal", &["terms","terms_sha256","at_ns","sequence","request","rejection"])?;
        let terms = jsonutil::object(p, "terms")?;
        let id = terms.str_field("request_id")?;
        let digest = Digest::of_json(terms);
        let at = p.int_field("at_ns")?;
        let state = p.str_field("request")?;
        let order = jsonutil::object(terms, "order")?;
        let expires = terms.str_field("deadline_ns")?.parse::<i64>().map_err(|_| fail())?;
        if event.event_type != DomainEventType::PersonalRequestChanged || id.is_empty()
            || p.uint_field::<u64>("sequence")? != event.sequence || at < 0 || event.logical_time.ticks_ns != at
            || p.str_field("terms_sha256")? != digest.hex()
            || !matches!(terms.str_field("schema")?, "myrmeon-order-request/1" | "myrmeon-order-request/2")
            || terms.str_field("account_scope")? != domain.str_field("account")?
            || terms.str_field("origin")? != "PERSONAL" || terms.str_field("book")? != "personal"
            || terms.uint_field::<u64>("authorization_generation")? != event.auth_generation
            || order.str_field("venue")? != domain.str_field("venue")?
            || order.str_field("product")? != domain.str_field("product")?
            || expires <= 0 || (at >= expires) != (state == "EXPIRED")
            || p.get("rejection").is_some() != (state == "REJECTED")
        {
            return Err(fail());
        }
        if state == "REJECTED" {
            let rejection = jsonutil::object(p, "rejection")?;
            fields(rejection, &["code", "detail"])?;
            if rejection.str_field("code")?.is_empty() { return Err(fail()); }
            rejection.str_field("detail")?;
        }
        let prior = requests.insert(id.to_owned(), (digest, at, state == "WAITING"));
        match prior {
            None if matches!(state, "WAITING" | "EXPIRED") => {}
            Some((old, start, true)) if old == digest && start <= at
                && matches!(state, "EXPIRED" | "REJECTED" | "WITHDRAWN") => {}
            _ => return Err(fail()),
        }
    }
    if rows.is_empty() || requests.values().any(|(_, _, waiting)| *waiting) { return Err(fail()); }
    Ok(())
}

// One historical ticket, one placement, one durable business refusal.
// Anything else (even a second apparently harmless book) needs recovery.
pub(super) fn rejected_ticket(service: &Json, binding: Digest, rows: &[Json], now_ns: i64) -> Result<()> {
    use myrmeon_core::strategy::{ExecutionAuthorization, StrategyManifest};
    let fail = || error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
    let domain = jsonutil::object(service, "domain")?;
    let [original] = jsonutil::array(service, "execution_authorizations")?.as_slice() else { return Err(fail()); };
    let reviewed = ExecutionAuthorization::from_json(original)?;
    let single = jsonutil::object(original,"single_execution")?;
    let expiry = original.int_field("expires_at_ns")?;
    if reviewed.strategy_id.as_str() != "single-order" || single.str_field("principal")? != "private-operator"
        || !reviewed.authorization_ref.starts_with("operator-") || !(1..=now_ns).contains(&expiry)
        || Digest::parse_hex(original.str_field("program_digest")?)? == Digest::ZERO
        || reviewed.manifest_digest == Digest::ZERO || !jsonutil::array(service,"allocations")?.is_empty()
        || !jsonutil::object(service,"execution_risk")?.bool_field("account_watch")?
        || rows.len() != 5
    {
        return Err(fail());
    }
    let mut commands = Vec::new();
    let mut command_ids = std::collections::BTreeSet::new();
    let mut times = [0u64; 3];
    let mut effects = Vec::new();
    let mut events = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let event = owner_event(service, row, i, (i == 3).then_some("desk-tickets"))?;
        if i < 3 {
            if event.event_type != DomainEventType::CapitalManagementInstalled
                || event.payload.str_field("settlement_asset")? != service.str_field("quote")?
            {
                return Err(fail());
            }
            let command = legacy_refusal_event(&event.payload, domain)?;
            if !command_ids.insert(command.command_id.clone()) { return Err(fail()); }
            commands.push(command);
            times[i] = event.payload.uint_field("authority_time_ms")?;
            effects.push(jsonutil::object(&event.payload,"effect")?.clone());
        }
        events.push(event);
    }
    let CapitalAction::Authorize(grant) = &commands[0].action else { return Err(fail()); };
    let CapitalAction::Allocate { allocation, task_id, .. } = &commands[1].action else { return Err(fail()); };
    let CapitalAction::ActivateContract { contract, .. } = &commands[2].action else { return Err(fail()); };
    let execution = single.str_field("id")?;
    let instrument = domain.str_field("instrument")?;
    let task = grant.task_limits.get("desktop").ok_or_else(fail)?;
    let now_ms = (now_ns / 1_000_000) as u64;
    if grant.credential_binding != binding || grant.generation != 1 || grant.task_limits.len() != 1
        || commands.iter().any(|command| command.grant_ref() != &grant.grant)
        || !times.is_sorted() || times[2] >= contract.expires_at_ms || times[2] >= grant.expires_at_ms
        || contract.expires_at_ms > grant.expires_at_ms || grant.expires_at_ms > now_ms
        || contract.expires_at_ms > now_ms || contract.expires_at_ms > (expiry / 1_000_000) as u64
        || grant.instruments.len() != 1 || !grant.instruments.iter().any(|id| id.as_str() == instrument)
        || task_id != "desktop" || allocation.strategy.as_str() != "desk-tickets" || allocation.pending_symbol.is_some()
        || allocation.amount > task.max_principal || allocation.amount > grant.principal_limit
        || contract.allocation_id != allocation.allocation_id || contract.strategy != allocation.strategy
        || contract.generation != 1 || contract.execution_id.as_deref() != Some(execution)
        || contract.definition.str_field("instrument")? != instrument
        || effects[1].get("affected_allocations") != effects[2].get("affected_allocations")
        || Cash::parse(effects[0].str_field("remaining_principal")?)? != grant.principal_limit
        || Cash::parse(effects[1].str_field("remaining_principal")?)? != grant.principal_limit.checked_sub(allocation.amount)?
        || effects[1].get("remaining_principal") != effects[2].get("remaining_principal")
    {
        return Err(fail());
    }

    closed_stop(&events[4])?;
    if events.iter().any(|event| event.auth_generation != reviewed.auth_generation) {
        return Err(fail());
    }
    let rejected = &events[3];
    let payload = &rejected.payload;
    let manifest = StrategyManifest::from_json(jsonutil::object(&contract.definition,"manifest")?)?;
    let proposal = DecisionProposal::from_json(jsonutil::object(payload,"original_proposal")?)?;
    let receipt = DecisionReceipt::from_json(jsonutil::object(payload,"receipt")?)?;
    let key = &proposal.decision_key;
    let [action] = proposal.actions.as_slice() else { return Err(fail()); };
    let order = action.to_json();
    if rejected.event_type != DomainEventType::DecisionRejected
        || manifest.digest() != contract.manifest_digest || manifest.strategy_id != contract.strategy
        || Digest::of_json(jsonutil::object(&contract.definition,"program")?) != contract.program_digest
        || manifest.strategy_version != format!("v{}", &Digest::of(execution.as_bytes()).hex()[..24])
        || proposal.strategy_instance != contract.strategy || key.strategy_id != contract.strategy
        || key.strategy_version != manifest.strategy_version || proposal.logical_run != rejected.logical_run
        || proposal.trigger_key.logical_run != rejected.logical_run || proposal.auth_generation != rejected.auth_generation
        || proposal.trigger_key.mode != myrmeon_core::ids::Mode::Live || key.trigger_digest != proposal.trigger_key.digest()
        || !action.is_placement() || order.str_field("instrument")? != instrument
        || order.str_field("venue")? != domain.str_field("venue")? || order.str_field("product")? != domain.str_field("product")?
        || payload.get("original_proposal") != Some(&proposal.to_json()) || payload.get("receipt") != Some(&receipt.to_json())
        || payload.str_field("payload_digest")? != proposal.payload_digest().hex()
        || payload.str_field("decision_key")? != key.as_string() || receipt.decision_key != key.as_string()
        || !matches!(&receipt.disposition, Disposition::Rejected { code } if !code.is_empty() && payload.str_field("code") == Ok(code.as_str()))
        || !receipt.order_refs.is_empty() || receipt.accepted_cursor != rejected.sequence - 1
    {
        return Err(fail());
    }
    Ok(())
}

fn check_stream(service: &Json, domain: &Json, history: History) -> Result<()> {
    let stream = RecoveryConfig::stream_id_for_risk_domain(string(domain, "risk_domain")?);
    let cfg = RecoveryConfig::from_json(
        &jsonutil::object(service, "recovery")?
            .clone()
            .set("stream_id", Json::str(&stream))
            .set("timeline", Json::str(string(service, "timeline")?))
            .set("boot_file", Json::str(string(service, "boot_file")?))
            .set("connect_timeout_ms", Json::int(3000)),
    )?;
    if !cfg
        .pg
        .host
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
    {
        return Err(error("LOCAL_JOURNAL_REQUIRED"));
    }
    let unavailable = |_| error("LIVE_OWNER_JOURNAL_UNAVAILABLE");
    let mut conn = PgConnection::connect(&cfg.pg).map_err(unavailable)?;
    conn.set_query_timeout(Duration::from_secs(3))
        .map_err(unavailable)?;
    let key = pg::quote_literal(&stream);
    if !matches!(history, History::Unused) {
        let run=pg::quote_literal(string(service,"logical_run")?);
        let personal = matches!(history, History::Personal);
        let domain_id = pg::quote_literal(string(domain, "risk_domain")?);
        let allowed = if personal {
            "event_type='PERSONAL_REQUEST_CHANGED'
             AND payload#>>'{payload,request}' IN ('WAITING','REJECTED','EXPIRED','WITHDRAWN')
             AND payload#>>'{payload,terms,request_id}' IS NOT NULL
             AND (payload#>'{payload,approved}') IS NULL"
        } else {
            "event_type='DECISION_REJECTED' OR (event_type='CAPITAL_MANAGEMENT_INSTALLED'
             AND payload#>>'{payload,command,action}' IN ('AUTHORIZE','ALLOCATE','ACTIVATE_CONTRACT'))"
        };
        // Only closed streams without any admitted request, fill, external movement or unknown event.
        let rows=conn.simple_query(&format!(
            "WITH events AS (SELECT * FROM myrmeon_journal.journal_events WHERE stream_id={key})
             SELECT payload::text FROM events
             WHERE (SELECT count(*)=1 AND min(epoch)=1 AND min(durable_prefix)=(SELECT count(*) FROM events)
                    FROM myrmeon_journal.journal_streams WHERE stream_id={key})
               AND (SELECT min(sequence)=1 AND max(sequence)=count(*) AND count(DISTINCT sequence)=count(*)
                    AND bool_and((epoch=1 AND logical_run={run} AND payload->>'domain_id'={domain_id}
                       AND payload->>'type'=event_type AND payload->>'sequence'=sequence::text
                       AND CASE WHEN sequence=(SELECT max(sequence) FROM events) THEN event_type='STOP_EFFECTIVE'
                                ELSE ({allowed}) END) IS TRUE) FROM events)
             ORDER BY sequence"
        )).map_err(unavailable)?;
        let fail = || error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
        if rows.is_empty() || (!personal && rows.len() != 5) { return Err(fail()); }
        let events = rows.into_iter().map(|row| {
            let [Some(payload)] = row.as_slice() else { return Err(fail()); };
            Json::parse(payload).map_err(|_| fail())
        }).collect::<Result<Vec<_>>>()?;
        if let History::Ticket(binding) = history {
            rejected_ticket(service, binding, &events, jsonutil::now_ns()).map_err(|_| fail())?;
        } else {
            rejected_personal(service, &events).map_err(|_| fail())?;
        }
        return Ok(());
    }
    let rows=conn.simple_query(&format!(
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM myrmeon_journal.journal_events WHERE stream_id={key}) OR
            EXISTS (SELECT 1 FROM myrmeon_journal.journal_streams WHERE stream_id={key} AND durable_prefix<>0)
            THEN 'occupied' ELSE 'empty' END"
    )).map_err(unavailable)?;
    if rows != vec![vec![Some("empty".to_string())]] {
        return Err(error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED"));
    }
    Ok(())
}

// An expired legacy one-shot can be retired only after a durable refusal
// and shutdown. The catalogue digest pins the journal and the original policy.
pub(super) fn rejected_only(row:&Json, expected:i64, prior:&str, service:&Json)->Result<()> {
    let fail=||error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
    let domain=jsonutil::object(service,"domain")?;
    let personal=jsonutil::object(service,"execution_risk")?.str_field("manual_operator")==Ok("personal-order-v1");
    let risk=jsonutil::object(service,"execution_risk")?;
    let grants=service.get("execution_authorizations").and_then(Json::as_array).ok_or_else(fail)?;
    let slots=slot_list(row)?;
    if Digest::of_json(service).hex()!=prior || slots.len()!=1 || slots[0].bool_field("used")!=Ok(true)
        || slots[0].int_field("revision")!=Ok(expected) || slots[0].str_field("approved_lane_sha256")!=Ok(prior)
        || service.get("series_authority").is_some()
        || !matches!(service.get("capital_management"),None|Some(Json::Bool(false)))
        || service.get("inventory").is_some_and(|v|v.as_array().is_none_or(|a|!a.is_empty()))
        || service.get("account_policy").is_some()
        || if personal {
            !grants.is_empty() || service.get("allocations").and_then(Json::as_array).is_none_or(|a|
                a.len()!=1 || a[0].str_field("strategy")!=Ok("desk-tickets"))
        } else {
            grants.len()!=1 || grants[0].str_field("strategy_id")!=Ok("single-order")
            || !(1..=jsonutil::now_ns()).contains(&grants[0].int_field("expires_at_ns")?)
            || grants[0].get("single_execution").and_then(|v|v.str_field("principal").ok())!=Some("private-operator")
            || risk.str_field("manual_operator")?!=grants[0].str_field("authorization_ref")?
        }
        || risk.as_object().is_none_or(|o|o.keys().any(|k|!matches!(k.as_str(),"manual_operator"|"account_watch")))
    {return Err(fail());}
    let history = if personal { History::Personal } else {
        History::Ticket(ticket_binding(row,expected,prior,domain.str_field("account")?)?)
    };
    check_stream(service,domain,history)
}

pub(super) fn inspect(store: &Store, account: &str, expected: i64, path: &str) -> Result<Json> {
    if !id(account) {
        return Err(error("INVALID_CREDENTIAL_REFERENCE"));
    }
    let doc = SecretJson(jsonutil::load(std::path::Path::new(path))?);
    let service = &doc.0;
    let catalogue = store.read()?;
    let row = catalogue
        .rows()?
        .get(account)
        .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    if revision(row, "revision")? != expected || string(row, "state")? != CONFIGURED {
        return Err(error("STALE_CREDENTIAL_REVISION"));
    }
    let slot = slot_list(row)?
        .iter()
        .find(|s| s.int_field("revision") == Ok(expected))
        .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    let previous = string(slot, "approved_lane_sha256")?;
    let state = |s: &str| Json::object().set("state", Json::str(s));
    if Digest::of_json(service).hex() != previous {
        return Ok(state("OTHER"));
    }
    let domain = jsonutil::object(service, "domain")?;
    let reference = Reference::parse(jsonutil::object(service, "venue")?)?
        .ok_or_else(|| error("LIVE_CREDENTIAL_REFERENCE_REQUIRED"))?;
    let binding = jsonutil::object(row, "binding")?;
    if string(service, "mode")? != "LIVE"
        || string(domain, "account")? != account
        || reference.id != account
        || reference.revision != expected
        || string(binding, "environment")? != "LIVE"
        || string(domain, "venue")? != string(binding, "venue")?
        || string(domain, "product")? != string(binding, "product")?
    {
        return Err(error("LIVE_CREDENTIAL_SCOPE_MISMATCH"));
    }
    if unused(row, expected, previous).is_err() {
        if let Ok(_lease)=store.account_lock(account) {
            if rejected_only(row,expected,previous,service).is_ok(){
                return Ok(state("EXPIRED_REJECTED").set("previous_sha256",Json::str(previous)));
            }
        }
        return Ok(state("OWNED"));
    }
    let grants = service
        .get("execution_authorizations")
        .and_then(Json::as_array)
        .ok_or_else(|| error("LIVE_GRANT_REQUIRED"))?;
    if grants.is_empty() && service.get("account_policy").is_none()
        && matches!(service.get("capital_management"), None | Some(Json::Bool(false)))
        && service.get("execution_risk").is_some_and(|risk| risk.str_field("manual_operator")==Ok("personal-order-v1")) {
        let _lease=store.account_lock(account)?;
        check_stream(service,domain,History::Unused)?;
        return Ok(state("EXPIRED_UNUSED").set("previous_sha256",Json::str(previous)));
    }
    if grants.len() != 1
        || service.get("series_authority").is_some()
        || service.get("capital_management").is_some()
        || !(1..=jsonutil::now_ns()).contains(&grants[0].int_field("expires_at_ns")?)
    {
        return Ok(state("RESERVED"));
    }
    let _lease = store.account_lock(account)?;
    check_stream(service, domain,History::Unused)?;
    Ok(state("EXPIRED_UNUSED").set("previous_sha256", Json::str(previous)))
}

pub(super) fn replace(
    store: &Store,
    account: &str,
    expected: i64,
    lane: &crate::service::ServiceConfig,
    request: &Json,
    digest: Digest,
    path: &str,
) -> Result<Json> {
    fields(
        request,
        &["service_config", "previous_sha256", "replacement_sha256"],
    )?;
    if !lane.personal_order_owner() {
    let [grant] = lane.execution_authorizations.as_slice() else {
        return Err(error("PERSONAL_LANE_REQUIRED"));
    };
    if !lane
            .execution_risk
            .as_ref()
            .is_some_and(|r| r.str_field("manual_operator") == Ok(grant.authorization_ref.as_str()))
        || string(request, "replacement_sha256")? != digest.hex()
        || lane
            .live_grant_details()
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row.int_field("expires_at_ns").ok())
            .is_none_or(|expiry| expiry <= jsonutil::now_ns())
    {
        return Err(error("PERSONAL_LANE_REQUIRED"));
    }
    }
    if string(request,"replacement_sha256")? != digest.hex() { return Err(error("LIVE_OWNER_CHANGED_OR_RECOVERY_REQUIRED")); }
    let proof = inspect(store, account, expected, string(request, "service_config")?)?;
    let previous = string(request, "previous_sha256")?;
    let source=SecretJson(jsonutil::load(std::path::Path::new(string(request,"service_config")?))?);
    if !lane.personal_order_owner() && source.0.get("execution_authorizations").and_then(Json::as_array).is_none_or(|g|g.len()!=1 || g[0].int_field("expires_at_ns").ok().is_none_or(|t|t>jsonutil::now_ns()))
        && proof.str_field("state")==Ok("EXPIRED_REJECTED") { return Err(error("PERSONAL_LANE_REQUIRED")); }
    if !matches!(proof.str_field("state"),Ok("EXPIRED_UNUSED"|"EXPIRED_REJECTED"))
        || proof.str_field("previous_sha256") != Ok(previous)
    {
        return Err(error("LIVE_OWNER_CHANGED_OR_RECOVERY_REQUIRED"));
    }
    commit_approval(
        store,
        account,
        expected,
        &lane.venue_name,
        lane.product,
        digest,
        true,
        Some((previous,Some(string(request,"service_config")?))),
        Some((path, &lane.risk_domain)),
    )
}
