//! Recovery of an expired approval that never became an economic owner.
//! The catalogue, not a launcher sentinel or a PID, is authoritative.
use super::*;
use crate::recovery::RecoveryConfig;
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
pub(super) fn legacy_refusal_event(event: &Json, domain: &Json) -> Result<()> {
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    use myrmeon_core::fixed::Cash;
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
    match command.action {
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
                || row.str_field("strategy_id")? != allocation.strategy.as_str() || row.str_field("task_id")? != task_id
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
    Ok(())
}

fn check_stream(service: &Json, domain: &Json, rejected: bool) -> Result<()> {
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
    if rejected {
        let run=pg::quote_literal(string(service,"logical_run")?);
        let domain_id=pg::quote_literal(string(domain,"domain_id")?);
        let personal = jsonutil::object(service,"execution_risk")?.str_field("manual_operator")==Ok("personal-order-v1");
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
            "WITH events AS (SELECT * FROM myrmeon_journal.journal_events WHERE stream_id={key}),
              latest AS (SELECT DISTINCT ON (payload#>>'{{payload,terms,request_id}}') payload#>>'{{payload,request}}' AS state
                FROM events WHERE event_type='PERSONAL_REQUEST_CHANGED'
                ORDER BY payload#>>'{{payload,terms,request_id}}',sequence DESC)
             SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM latest WHERE state='WAITING')
               AND NOT EXISTS(SELECT 1 FROM events c WHERE c.event_type='CAPITAL_MANAGEMENT_INSTALLED'
                  AND NOT EXISTS(SELECT 1 FROM events r WHERE r.event_type='DECISION_REJECTED' AND r.sequence>c.sequence))
               AND (SELECT count(*)=1 AND min(epoch)=1 AND min(durable_prefix)=(SELECT count(*) FROM events)
                    FROM myrmeon_journal.journal_streams WHERE stream_id={key})
               AND (SELECT min(sequence)=1 AND max(sequence)=count(*) AND count(DISTINCT sequence)=count(*)
                    AND bool_and((epoch=1 AND logical_run={run} AND payload->>'domain_id'={domain_id}
                       AND payload->>'type'=event_type AND payload->>'sequence'=sequence::text
                       AND CASE WHEN sequence=(SELECT max(sequence) FROM events) THEN event_type='STOP_EFFECTIVE'
                                ELSE ({allowed}) END) IS TRUE) FROM events)
               THEN 'clear' ELSE 'blocked' END,
               (SELECT coalesce(jsonb_agg(payload->'payload' ORDER BY sequence),'[]'::jsonb)::text
                  FROM events WHERE event_type='CAPITAL_MANAGEMENT_INSTALLED')"
        )).map_err(unavailable)?;
        let fail = || error("LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED");
        let [row] = rows.as_slice() else { return Err(fail()); };
        let [Some(status), Some(payloads)] = row.as_slice() else { return Err(fail()); };
        if status != "clear" { return Err(fail()); }
        let events = Json::parse(payloads).map_err(|_| fail())?;
        for event in events.as_array().ok_or_else(fail)? {
            legacy_refusal_event(event,domain).map_err(|_| fail())?;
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
    check_stream(service,domain,true)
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
        check_stream(service,domain,false)?;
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
    check_stream(service, domain,false)?;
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
