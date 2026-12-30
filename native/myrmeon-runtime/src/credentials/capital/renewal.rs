//! A private controlled operator evaluates one occurrence at a time. The Service
//! owns the two-event extension and checks STOP again before accepting it.
use super::*;
use myrmeon_core::capital::GrantExtension;
use myrmeon_core::error::EconError;
use std::time::{SystemTime, UNIX_EPOCH};

mod schedule;

fn invalid() -> EconError {
    error("RENEWAL_STATE_INVALID")
}
fn stale() -> EconError {
    error("RENEWAL_REVIEW_STALE")
}
fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .filter(|t| *t < i64::MAX as u64)
        .ok_or_else(|| error("RENEWAL_CLOCK_INVALID"))
}

pub(super) fn check_lane(lane: &ServiceConfig) -> Result<()> {
    if lane.mode != Mode::LiveControlled
        || lane.product != Product::Spot
        || lane.capital_fixture.is_none()
        || lane.live_credential_ref().is_none()
        || lane.manual_operator() != Some("private-operator")
        || !lane.has_manual_book()
    {
        return Err(error("RENEWAL_CONTROLLED_DESK_REQUIRED"));
    }
    Ok(())
}

fn path(store: &Store, id: &Identity) -> std::path::PathBuf {
    store.path.join(format!("renewal-{}.sec", id.owner.hex()))
}

fn field<'a>(row: &'a Json, name: &str) -> Result<&'a Json> {
    row.get(name).ok_or_else(invalid)
}

fn read_grant(raw: &Json, binding: Digest) -> Result<CapitalGrant> {
    let grant = CapitalGrant::read(raw)?;
    if grant.to_json() != *raw
        || grant.revoked
        || grant.credential_binding != binding
        || grant.principal != "private-operator"
        || grant.expires_at_ms.is_none()
    {
        return Err(stale());
    }
    Ok(grant)
}

// The encrypted operator store records one rule per owner. A cancelled row is a
// tombstone so repeating the old opt-in cannot restore a cancelled instruction.
fn load(store: &Store, id: &Identity) -> Result<Json> {
    let row = match storage::read(&path(store, id)) {
        Ok(bytes) => parse(&bytes)?.0.clone(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Json::Null),
        Err(_) => return Err(error("RENEWAL_STORE_UNAVAILABLE")),
    };
    fields(
        &row,
        &[
            "schema",
            "owner",
            "binding",
            "rule",
            "original",
            "prior_expiry_ms",
            "pending",
            "proof",
            "last_command",
            "cancelled",
            "clock_ms",
            "parent_revision",
        ],
    )?;
    if row.str_field("schema")? != "myrmeon-controlled-renewal/1"
        || row.str_field("owner")? != id.owner.hex()
        || row.str_field("binding")? != id.binding.hex()
    {
        return Err(stale());
    }
    let original = read_grant(field(&row, "original")?, id.binding)?;
    schedule::verify_initial(field(&row, "rule")?, &original)?;
    row.bool_field("cancelled")?;
    row.uint_field::<u64>("clock_ms")?;
    row.uint_field::<u64>("prior_expiry_ms")?;
    Ok(row)
}

fn revision(row: &Json) -> String {
    Digest::of_json(row).hex()
}

fn save(store: &Store, entry: &Member, doc: &Json, before: &Json, after: &Json) -> Result<()> {
    // Never hold this lock across an IPC request. Match both the private
    // operator state and the current lane again at the linearization point.
    let _guard = store.edit_lock()?;
    let latest = member(store, doc, entry.request.str_field("action")?)?;
    if latest.identity.owner != entry.identity.owner
        || latest.identity.binding != entry.identity.binding
        || load(store, &latest.identity)? != *before
    {
        return Err(stale());
    }
    storage::replace(
        &path(store, &latest.identity),
        Zeroizing::new(after.canonical_bytes()),
    )
    .map_err(|_| error("RENEWAL_COMMIT_UNCONFIRMED"))
}

fn view(state: &Json, status: &str) -> Json {
    let item = |k| state.get(k).cloned().unwrap_or(Json::Null);
    Json::object()
        .set("status", Json::str(status))
        .set("revision", Json::str(revision(state)))
        .set("rule", item("rule"))
        .set("prior_expiry_ms", item("prior_expiry_ms"))
        .set("last_command", item("last_command"))
        .set("pending", Json::Bool(item("pending") != Json::Null))
}

fn call(entry: &Member, request: &Json) -> Result<Json> {
    let boot = boot_namespace(&entry.client.boot_file)
        .map_err(|_| error("CAPITAL_CONTROL_BOOT_UNAVAILABLE"))?;
    control_client::capital(&entry.client, &boot, &entry.principal, request)
}

fn snapshot(entry: &Member, lane: &ServiceConfig) -> Result<(CapitalGrant, Json)> {
    let status = call(entry, &Json::object().set("action", Json::str("STATUS")))?;
    let cap = field(&status, "capital")?;
    let grant = read_grant(field(cap, "grant")?, entry.identity.binding)?;
    if status.str_field("status")? != "OK"
        || cap.str_field("projection")? != "DURABLE"
        || cap.bool_field("grant_expired")?
        || cap.get("pending") != Some(&Json::Null)
        || !lane.accepts_principal_grant(&grant)
    {
        return Err(error("RENEWAL_INACTIVE_OR_UNSETTLED"));
    }
    check_switched_projection(cap, &grant)?;
    // Only an eligible, non-stopped owner can produce this fresh review.
    let proof = status
        .get("grant_extension_review")
        .ok_or_else(|| error("RENEWAL_OWNER_PROOF_UNAVAILABLE"))?;
    Ok((grant, proof.clone()))
}

fn current_time(row: &Json) -> Result<u64> {
    checked_time(row, now_ms()?)
}

fn checked_time(row: &Json, now: u64) -> Result<u64> {
    if *row != Json::Null && now < row.uint_field::<u64>("clock_ms")? {
        return Err(error("RENEWAL_CLOCK_ROLLBACK"));
    }
    Ok(now)
}

fn install(
    store: &Store,
    entry: &Member,
    lane: &ServiceConfig,
    doc: &Json,
    row: &Json,
) -> Result<Json> {
    let req = &entry.request;
    fields(req, &["action", "revision", "rule"])?;
    let rule = field(req, "rule")?;
    if req.str_field("revision")? != revision(row)
        || (*row != Json::Null
            && (!row.bool_field("cancelled")?
                || field(row, "rule")?.str_field("rule_id")? == rule.str_field("rule_id")?))
    {
        return Err(stale());
    }
    // A cancelled occurrence may have crossed the Service admission boundary.
    // Do not discard the only reference to an unresolved command on re-opt-in.
    if *row != Json::Null && field(row, "pending")? != &Json::Null {
        return Err(error("RENEWAL_UNRESOLVED_OCCURRENCE"));
    }
    let (grant, proof) = snapshot(entry, lane)?;
    let now = current_time(row)?;
    schedule::validate(rule, &grant, &proof, now)?;
    let next = Json::object()
        .set("schema", Json::str("myrmeon-controlled-renewal/1"))
        .set("owner", Json::str(entry.identity.owner.hex()))
        .set("binding", Json::str(entry.identity.binding.hex()))
        .set("parent_revision", Json::str(revision(row)))
        .set("rule", rule.clone())
        .set("original", grant.to_json())
        .set(
            "prior_expiry_ms",
            field(rule, "previous_expires_at_ms")?.clone(),
        )
        .set("pending", Json::Null)
        .set("proof", Json::Null)
        .set("last_command", Json::Null)
        .set("cancelled", Json::Bool(false))
        .set("clock_ms", Json::int(now as i64));
    save(store, entry, doc, row, &next)?;
    Ok(view(&next, "ACTIVE"))
}

// The Service consults the current rule for a scheduled command instead of
// adding a permanent manual approval to the catalogue. Withdrawal invalidates
// any future verification. An already admitted intent may still settle.
pub(super) fn verify_pending(
    store: &Store,
    lane: &ServiceConfig,
    id: &Identity,
    request: &Json,
) -> Result<Digest> {
    check_lane(lane)?;
    let _guard = store.edit_lock()?;
    let row = load(store, id)?;
    if row.bool_field("cancelled")? || field(&row, "pending")? != request {
        return Err(stale());
    }
    let original = read_grant(field(&row, "original")?, id.binding)?;
    let prior = row.uint_field::<u64>("prior_expiry_ms")?;
    let mut current = original.clone();
    current.expires_at_ms = Some(prior);
    let planned = schedule::due(
        field(&row, "rule")?,
        &original,
        &current,
        field(&row, "proof")?,
        prior,
        current_time(&row)?,
    )?;
    if !lane.accepts_principal_grant(&current)
        || planned.as_ref().map(GrantExtension::to_json).as_ref() != Some(request)
    {
        return Err(stale());
    }
    Ok(id.binding)
}

fn exact_receipt(request: &Json, result: &Json) -> Result<()> {
    if result.str_field("status")? != "DURABLE" {
        return Err(stale());
    }
    let receipt = field(result, "receipt")?;
    let effect = field(receipt, "effect")?;
    let digest = receipt.str_field("event_id")?;
    if receipt.str_field("command_id")? != request.str_field("command_id")?
        || receipt.str_field("command_digest")? != Digest::of_json(request).hex()
        || receipt.uint_field::<u64>("sequence")? == 0
        || receipt.uint_field::<u64>("epoch")? == 0
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || effect.get("grant_extension") != Some(request)
        || field(effect, "credits")?
            .as_array()
            .is_none_or(|v| !v.is_empty())
    {
        return Err(error("RENEWAL_RECEIPT_MISMATCH"));
    }
    Ok(())
}

fn confirm(store: &Store, entry: &Member, doc: &Json, row: &Json, result: &Json) -> Result<Json> {
    let request = field(row, "pending")?;
    exact_receipt(request, result)?;
    let next = row
        .clone()
        .set("last_command", request.clone())
        .set("pending", Json::Null)
        .set("proof", Json::Null)
        .set("prior_expiry_ms", field(request, "expires_at_ms")?.clone())
        .set("clock_ms", Json::int(current_time(row)? as i64));
    save(store, entry, doc, row, &next)?;
    let status = if next.bool_field("cancelled")? {
        "CANCELLED"
    } else {
        "EXTENDED"
    };
    Ok(view(&next, status))
}

fn lookup(entry: &Member, request: &Json) -> Result<Option<Json>> {
    let query = Json::object()
        .set("action", Json::str("STATUS"))
        .set("grant_id", field(request, "grant_id")?.clone())
        .set(
            "grant_generation",
            field(request, "grant_generation")?.clone(),
        )
        .set("desktop_commands", Json::array(vec![request.clone()]));
    let reply = call(entry, &query)?;
    if reply.str_field("status")? != "OK" {
        return Err(stale());
    }
    let receipts = field(&reply, "receipts")?.as_array().ok_or_else(invalid)?;
    if receipts.len() > 1 {
        return Err(invalid());
    }
    Ok(receipts.first().cloned())
}

fn tick(
    store: &Store,
    entry: &Member,
    lane: &ServiceConfig,
    doc: &Json,
    mut row: Json,
) -> Result<Json> {
    let pending = field(&row, "pending")?;
    if *pending != Json::Null {
        // A lost response can only advance the cursor through the exact original
        // receipt. A manual change to the same deadline is never a substitute.
        if let Some(receipt) = lookup(entry, pending)? {
            if receipt.str_field("status")? == "DURABLE" {
                return confirm(store, entry, doc, &row, &receipt);
            }
            return Ok(view(&row, "PENDING"));
        }
    }
    let (grant, proof) = snapshot(entry, lane)?;
    let now = current_time(&row)?;
    let rule = field(&row, "rule")?;
    let original = read_grant(field(&row, "original")?, entry.identity.binding)?;
    let prior = row.uint_field::<u64>("prior_expiry_ms")?;
    let Some(command) = schedule::due(rule, &original, &grant, &proof, prior, now)? else {
        let end = rule
            .get("end_ms")
            .and_then(|_| rule.uint_field::<u64>("end_ms").ok());
        let next = prior.checked_add(rule.uint_field::<u64>("duration_ms")?);
        let capped = next.is_none_or(|t| end.is_some_and(|cap| t > cap));
        return Ok(view(&row, if capped { "INACTIVE" } else { "EARLY" }));
    };
    let request = command.to_json();
    extension::validate_command(lane, &request)?;
    if *pending == Json::Null {
        let next = row
            .clone()
            .set("pending", request.clone())
            .set("proof", proof)
            .set("clock_ms", Json::int(now as i64));
        save(store, entry, doc, &row, &next)?;
        row = next;
    } else if *pending != request || field(&row, "proof")? != &proof {
        return Err(stale());
    }
    // No operator lock over IPC. The Service re-verifies the exact pending
    // occurrence, then uses the ordinary intent, deadline and ACK path.
    #[cfg(feature = "client-range-fixtures")]
    if std::env::var("MYRMEON_TEST_RENEWAL_CUT").as_deref() == Ok("before-ipc") {
        std::process::exit(86);
    }
    match call(entry, &request) {
        Ok(result) if result.str_field("status") == Ok("DURABLE") => {
            #[cfg(feature = "client-range-fixtures")]
            if std::env::var("MYRMEON_TEST_RENEWAL_CUT").as_deref() == Ok("after-receipt") {
                std::process::exit(87);
            }
            confirm(store, entry, doc, &row, &result)
        }
        _ => Ok(view(&row, "PENDING")),
    }
}

// A separate owner process is explicitly started by the operator. With no
// watcher, neither Trading Service nor any strategy Worker acquires a timer.
fn watch(store: &Store, doc: &Json) -> Result<Json> {
    let req = field(doc, "request")?;
    fields(req, &["action", "rule_id", "max_occurrences"])?;
    let mut limit = match field(req, "max_occurrences")? {
        Json::Null => None,
        _ => Some(req.uint_field::<u64>("max_occurrences")?),
    };
    if limit == Some(0) {
        return Err(invalid());
    }
    let (first, _) = member_and_lane(store, doc, "RENEWAL_WATCH")?;
    let mut previous = 0;
    let mut pinned = None;
    loop {
        let row = load(store, &first.identity)?;
        let rule = field(&row, "rule")?;
        if req.str_field("rule_id")? != rule.str_field("rule_id")? {
            return Err(stale());
        }
        let key = Digest::of_json(&Json::array(vec![
            rule.clone(),
            field(&row, "parent_revision")?.clone(),
        ]));
        if pinned.get_or_insert(key) != &key {
            return Err(stale());
        }
        if row.bool_field("cancelled")? {
            return Ok(view(&row, "CANCELLED"));
        }
        let now = current_time(&row)?;
        if now < previous {
            return Err(error("RENEWAL_CLOCK_ROLLBACK"));
        }
        previous = now;
        let prior = row.uint_field::<u64>("prior_expiry_ms")?;
        let wait = prior
            .saturating_sub(rule.uint_field::<u64>("lead_ms")?)
            .saturating_sub(now);
        if field(&row, "pending")? == &Json::Null && wait > 0 {
            std::thread::sleep(std::time::Duration::from_millis(wait.min(5_000)));
            continue;
        }
        // Reopen the lane at each opportunity and refuse a replacement owner.
        let (entry, lane) = member_and_lane(store, doc, "RENEWAL_WATCH")?;
        if entry.identity.owner != first.identity.owner
            || entry.identity.binding != first.identity.binding
        {
            return Err(stale());
        }
        let result = tick(store, &entry, &lane, doc, row)?;
        if result.str_field("status")? != "EXTENDED" {
            return Ok(result);
        }
        if let Some(left) = limit.as_mut() {
            *left -= 1;
            if *left == 0 {
                return Ok(result);
            }
        }
    }
}

pub(super) fn command(doc: &Json) -> Result<Json> {
    let store = Store::local()?;
    let action = field(doc, "request")?.str_field("action")?;
    if action == "RENEWAL_WATCH" {
        return watch(&store, doc);
    }
    if !matches!(
        action,
        "RENEWAL_SET" | "RENEWAL_STATUS" | "RENEWAL_CANCEL" | "RENEWAL_TICK" | "RENEWAL_RECONCILE"
    ) {
        return Err(error("UNKNOWN_RENEWAL_ACTION"));
    }
    let (entry, lane) = member_and_lane(&store, doc, action)?;
    let row = load(&store, &entry.identity)?;
    let req = &entry.request;
    match action {
        "RENEWAL_SET" => install(&store, &entry, &lane, doc, &row),
        "RENEWAL_STATUS" => {
            fields(req, &["action"])?;
            Ok(view(
                &row,
                if row == Json::Null {
                    "DISABLED"
                } else if row.bool_field("cancelled")? {
                    "CANCELLED"
                } else if field(&row, "pending")? != &Json::Null {
                    "PENDING"
                } else {
                    "ACTIVE"
                },
            ))
        }
        _ => {
            if req.str_field("rule_id")? != field(&row, "rule")?.str_field("rule_id")? {
                return Err(stale());
            }
            if action == "RENEWAL_RECONCILE" {
                // This path can only inspect a receipt. Never route through tick,
                // which can submit a command when a receipt is absent.
                fields(req, &["action", "rule_id", "revision"])?;
                if req.str_field("revision")? != revision(&row) || !row.bool_field("cancelled")? {
                    return Err(stale());
                }
                let pending = field(&row, "pending")?;
                if *pending != Json::Null {
                    if let Some(result) = lookup(&entry, pending)? {
                        if result.str_field("status")? == "DURABLE" {
                            return confirm(&store, &entry, doc, &row, &result);
                        }
                    }
                }
                return Ok(view(&row, "CANCELLED"));
            }
            if action == "RENEWAL_CANCEL" {
                fields(req, &["action", "rule_id", "revision"])?;
                if req.str_field("revision")? != revision(&row) {
                    return Err(stale());
                }
                if !row.bool_field("cancelled")? {
                    // A clock fault must never prevent withdrawal or reduce the floor.
                    let prior = row.uint_field::<u64>("clock_ms")?;
                    let floor = now_ms().unwrap_or(prior).max(prior);
                    let next = row
                        .clone()
                        .set("clock_ms", Json::int(floor as i64))
                        .set("cancelled", Json::Bool(true));
                    save(&store, &entry, doc, &row, &next)?;
                    return Ok(view(&next, "CANCELLED"));
                }
            } else {
                fields(req, &["action", "rule_id"])?;
            }
            if row.bool_field("cancelled")? {
                return Ok(view(&row, "CANCELLED"));
            }
            tick(&store, &entry, &lane, doc, row)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_clock_floor_is_preserved_across_replacement() {
        assert_eq!(checked_time(&Json::Null, 50).unwrap(), 50);
        for cancelled in [false, true] {
            let state = Json::object()
                .set("clock_ms", Json::int(51))
                .set("cancelled", Json::Bool(cancelled));
            assert!(checked_time(&state, 50).is_err());
            assert_eq!(checked_time(&state, 51).unwrap(), 51);
            assert_eq!(checked_time(&state, 52).unwrap(), 52);
        }
    }
}
