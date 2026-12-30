//! One Binance namespace for static, managed and manual issuers. A range
//! records immutable activation identities, never permission to trade.
use super::*;
use crate::service::{EconError, Result};
use myrmeon_core::core::ClientSlot;
pub(in crate::service) mod restart;

fn invalid() -> EconError {
    EconError::Conflict { what: "NATIVE_CLIENT_ID_BOUND_UNVERIFIED" }
}

pub(in crate::service) fn enabled(c: &ServiceConfig) -> bool {
    c.recovery.as_ref().and_then(|r| r.get("native_client_range")).and_then(Json::as_bool) == Some(true)
}

/// A caller-supplied identifier alone can never establish ownership.
pub(in crate::service) fn observation(rt: &Runtime, query: &Json) -> Json {
    let candidate = || -> Option<Json> {
        let core = rt.core();
        let d = &core.config().descriptor;
        if !enabled(&rt.config) || !rt.economic_restore_complete || !rt.restore.reconciled_in_memory
            || rt.journal_invalid_batch || rt.journal_integrity_fault.is_some()
            || query.str_field("account").ok()? != d.account.as_str()
            || query.str_field("venue").ok()? != d.venue.as_str()
            || query.str_field("product").ok()? != d.product.as_str()
        { return None; }
        core.current_native_client_slots()?;
        Some(core.client_tag_hint(&d.account, &d.venue, d.product, query.str_field("client_order_id").ok()?))
    };
    Json::object()
        .set("source", Json::str("SUPPLIED_CLIENT_ID"))
        .set("attribution", Json::str("EXTERNAL"))
        .set("ownership_proven", Json::Bool(false))
        .set("management_authorized", Json::Bool(false))
        .set("candidate", candidate().unwrap_or(Json::Null))
}

fn encoding(width: usize, requested: Option<&Json>) -> Result<ClientIdFormat> {
    match requested {
        Some(v) if v.as_str() == Some("DECIMAL") && (32..=34).contains(&width) =>
            Ok(ClientIdFormat::Decimal),
        value if value.is_none_or(|v| v.as_str() == Some("TAGGED_V1"))
            && (1..=31).contains(&width) => Ok(ClientIdFormat::TaggedV1),
        _ => Err(invalid()),
    }
}

fn format(c: &ServiceConfig) -> Result<ClientIdFormat> {
    encoding(c.client_namespace.len(), c.recovery.as_ref().and_then(|r| r.get("native_client_format")))
}

pub(super) fn wire_format(c: &ServiceConfig) -> Result<&'static str> {
    Ok(match format(c)? {
        ClientIdFormat::TaggedV1 => "TAGGED_V1",
        ClientIdFormat::Decimal => "DECIMAL",
    })
}

pub(in crate::service) fn validate(c: &ServiceConfig) -> Result<()> {
    if c.recovery.as_ref().and_then(|r| r.get("native_client_range"))
        .is_none_or(|v| v.as_bool() == Some(false)) {
        if c.recovery.as_ref().is_some_and(|r| r.get("native_client_format").is_some()) {
            return Err(invalid());
        }
        return Ok(());
    }
    format(c)?;
    let local = |a: &str| a.parse::<std::net::SocketAddr>().is_ok_and(|s| s.ip().is_loopback());
    if !enabled(c) || !matches!(c.mode, Mode::LiveControlled | Mode::Live) || c.venue_name != "binance"
        || !matches!(c.product, Product::Spot | Product::Perpetual)
        || !c.binance.as_ref().is_some_and(|b| b.credential.is_some()
            || c.mode == Mode::LiveControlled && b.local_synthetic())
        || c.polymarket.is_some() || !local(&c.journal_addr) || !local(&c.bind)
        || c.token.is_empty() || c.control_token.is_empty() || c.token == c.control_token
        || c.client_namespace.is_empty() || c.execution_authorizations.len() >= 1296
        || c.execution_authorizations.is_empty() && c.opening_book.is_none()
            && c.strategy_management.is_none() && !c.has_manual_book()
        || c.execution_authorizations.iter().any(|grant| {
            let id = grant.strategy_id.as_str();
            // The static Worker installation gate requires a funded allocation.
            !c.allocations.iter().any(|(book, _, _)| book == id)
                || c.live_programs.get(&grant.strategy_id).is_none_or(|v| *v == Digest::ZERO)
                || grant.manifest_digest == Digest::ZERO
        })
    {
        return Err(invalid());
    }
    Ok(())
}

fn slots(c: &ServiceConfig, core: &EconomicCore) -> Result<Vec<ClientSlot>> {
    let mut table = c.execution_authorizations.iter().enumerate().map(|(i, grant)| {
        let program = c.live_programs.get(&grant.strategy_id).ok_or_else(invalid)?;
        // A restarted lane is stopped until the controller consumes a new
        // per-strategy approval. Reconstruct its generation without changing
        // the original grant, account origin or historical activation.
        if grant.auth_generation > core.auth_generation()
            || core.stream_epoch() == 1 && grant.auth_generation != core.auth_generation()
        { return Err(invalid()); }
        let mut pin = grant.to_json().set("program_digest", Json::str(program.hex()));
        if let Some(single) = c.single_contract.as_ref().filter(|s| s.strategy == grant.strategy_id) {
            pin = pin.set("single_id", Json::str(&single.id)).set("principal", Json::str(&single.principal));
        }
        core.bound_client_slot(c.account_origin, (i+1) as u16, &grant.strategy_id,
            &grant.strategy_version, Some(Digest::of_json(&pin)))
    }).collect::<Result<Vec<_>>>()?;
    let capital = core.capital();
    for contract in capital.contracts() {
        let book = &contract.strategy;
        if capital.confirmed_contract(book).is_none() { continue; }
        let version = contract.definition.get("manifest").ok_or_else(invalid)?
            .str_field("strategy_version")?;
        let slot = u16::try_from(table.len() + 1).map_err(|_| invalid())?;
        table.push(core.managed_client_slot(c.account_origin, slot, book, version)?);
    }
    Ok(table)
}

// No hash of a program or contract on the proposal or ordinary ACK path.
// Service configuration is immutable. A new managed instance advances its
// generation, and a scoped static restart advances the authority generation.
pub(super) fn changed(rt: &Runtime) -> bool {
    let Some(rows) = rt.core().current_native_client_slots() else { return true };
    let mut rows = rows.iter();
    for grant in &rt.config.execution_authorizations {
        if !rows.next().is_some_and(|r| r.book == grant.strategy_id
            && r.generation == rt.core().auth_generation()) { return true; }
    }
    let capital = rt.core().capital();
    for contract in capital.contracts() {
        if capital.confirmed_contract(&contract.strategy).is_none() { continue; }
        if !rows.next().is_some_and(|r| r.book == contract.strategy
            && r.generation == contract.generation) { return true; }
    }
    rows.next().is_some()
}

fn marker(e: &DomainEvent) -> Json {
    Json::object().set("schema", Json::str("myrmeon-native-client-session/1"))
        .set("event_id", Json::str(e.event_id.hex()))
        .set("sequence", Json::int(e.sequence as i64))
        .set("epoch", Json::int(e.stream_epoch as i64))
}

// A crash can lose the ACK or the subsequent epoch-file replacement.
// Only replay of the *same* durable reservation can bridge that one gap.
// Every earlier predecessor, opening and session is independently checked.
fn verified_pin(core: &EconomicCore, observed: &Json, row: &DomainEvent) -> Result<bool> {
    if observed == &marker(row) { return Ok(true); }
    let anchor = row.payload.str_field("recovery_anchor")?;
    if core.client_range_is_extension() {
        let previous = core.client_range_predecessor().ok_or_else(invalid)?;
        return Ok(observed == &marker(previous)
            && previous.stream_epoch == row.stream_epoch
            && anchor == previous.event_id.hex()
            && row.payload.str_field("predecessor")? == anchor);
    }
    Ok(observed.str_field("schema")? == "myrmeon-native-client-fence/1"
        && Digest::of_json(observed).hex() == anchor
        && observed.str_field("writer")? == row.payload.str_field("session_id")?
        && observed.int_field("start")? == row.payload.int_field("start")?
        && observed.int_field("end_exclusive")? == row.payload.int_field("end_exclusive")?)
}

pub(in crate::service) fn bind(
    c: &ServiceConfig, core: &mut EconomicCore, restore: &RestoreState,
    prior: Option<Digest>, owner: Option<&Json>, epoch_record: Json, witness: &Json,
) -> Result<(Session, Json)> {
    validate(c)?;
    // Reject stale or unbound grants before persisting a writer fence. Recheck
    // at reservation because a generation can change while the Journal connects.
    slots(c, core)?;
    core.fence_native_client_ids()?;
    let writer = Digest::of_json(owner.ok_or_else(invalid)?);
    let start = witness.uint_field::<u64>("upper_exclusive")?;
    let inventory = witness.get("inventory").ok_or_else(invalid)?;
    if inventory.uint_field::<u64>("upper_exclusive")? != start
        || witness.str_field("schema")? != if c.binance.as_ref().is_some_and(|b| b.local_synthetic())
            && c.recovery.as_ref().is_some_and(|r| r.get("native_client_inventory").is_none()
                && r.get("native_client_inventory_sha256").is_none()) {
            "myrmeon-local-client-bound/1"
        } else { "myrmeon-native-client-bound/1" }
        || witness.str_field("account")? != c.account
        || witness.str_field("namespace")? != c.client_namespace
        || witness.str_field("venue")? != c.venue_name
        || !witness.bool_field("complete")? || !witness.bool_field("exclusive")?
        || start == 0
        || !restore.reconciled_in_memory || restore.personal_liability_only
        || restore.epoch != core.stream_epoch() || restore.durable_prefix > core.seq()
    {
        return Err(invalid());
    }
    let mut start = start;
    let mut replay_unsealed = false;
    if restore.epoch == 1 {
        if inventory.str_field("product")? != c.product.as_str()
            || inventory.int_field("count")? != 0 || inventory.get("next") != Some(&Json::Null)
            || inventory.get("orders") != Some(&Json::array(vec![]))
            || inventory.get("settlements") != Some(&Json::array(vec![]))
            || prior.is_some() || restore.durable_prefix != 0 || core.client_range_head().is_some()
            || start != 1 || core.next_client_ordinal() != 1 { return Err(invalid()); }
    } else if let Some(e) = core.client_range_head() {
        let old = jsonutil::load(&c.status_file.with_extension("epoch"))?;
        if e.stream_epoch + 1 != restore.epoch || e.sequence > restore.durable_prefix
            || !verified_pin(core, old.get(FIELD).ok_or_else(invalid)?, e)?
            || e.payload.str_field("format")? != wire_format(c)?
            || e.payload.str_field("opening_digest")? != c.account_origin.hex()
            || e.payload.str_field("session_id")? != prior.ok_or_else(invalid)?.hex()
        {
            return Err(invalid());
        }
        replay_unsealed = old.get(FIELD) != Some(&marker(e));
        // A peer cannot observe a retired tail or a proven-not-sent order.
        // The pinned Journal interval covers both, even on an idle writer.
        start = start.max(core.reserved_client_upper_bound().ok_or_else(invalid)?);
    } else {
        let old = jsonutil::load(&c.status_file.with_extension("epoch"))?;
        if old != c.epoch_record(1) || restore.epoch != 2
            || core.closed_native_client_bound(restore.durable_prefix) != Some(start)
        {
            return Err(invalid());
        }
    }
    // Avoid retiring a full million IDs for idle sessions. The first use
    // reaches the normal prefetch threshold without waiting for a new ACK.
    let end = limit(c, start, threshold(c) + 1).ok_or_else(invalid)?;
    // The account frontier lives outside the restorable Journal and
    // epoch tree. Never recreate a missing seal for an activated writer.
    // A validated one-step ACK gap may complete the original reservation.
    c.binance.as_ref().ok_or_else(invalid)?.client_frontier(c, core, replay_unsealed)?;
    let fence = Json::object().set("schema", Json::str("myrmeon-native-client-fence/1"))
        .set("writer", Json::str(writer.hex()))
        .set("witness", Json::str(Digest::of_json(witness).hex()))
        .set("start", Json::int(start as i64)).set("end_exclusive", Json::int(end as i64));
    Ok((Session::Preparing { writer, start, end, anchor: Digest::of_json(&fence) },
        epoch_record.set(FIELD, fence)))
}

fn space(format: ClientIdFormat, prefix: usize) -> Option<u64> {
    let (base, overhead) = match format {
        ClientIdFormat::TaggedV1 => (36u64, 4),
        ClientIdFormat::Decimal => (10u64, 1),
    };
    let width = (CLIENT_ORDER_ID_MAX_LEN - overhead).checked_sub(prefix)?;
    Some(base.checked_pow(width as u32).unwrap_or(u64::MAX).min(i64::MAX as u64))
}

// Leave room for later activations and new writers in small namespaces.
// Prefetch while the predecessor can still admit a batch.
fn block(ceiling: u64) -> u64 {
    (ceiling / 16).clamp(3, 1_000_000)
}

pub(super) fn threshold(c: &ServiceConfig) -> u64 {
    let Some(ceiling) = format(c).ok().and_then(|f| space(f, c.client_namespace.len())) else {
        return 0;
    };
    (block(ceiling) / 2).min(RENEW_AT)
}

pub(super) fn limit(c: &ServiceConfig, start: u64, count: u64) -> Option<u64> {
    let ceiling = space(format(c).ok()?, c.client_namespace.len())?;
    let end = start.saturating_add(count.min(block(ceiling))).min(ceiling);
    (start < end).then_some(end)
}

pub(super) fn reserve(rt: &mut Runtime, mut req: ClientRangeRequest) -> Result<DomainEvent> {
    req.format = format(&rt.config)?;
    req.slots = slots(&rt.config, rt.core())?;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    if matches!(rt.client_session, Session::NativeConfirmed(_)) {
        if rt.core().current_native_client_slots() == Some(req.slots.as_slice()) {
            rt.core_mut().extend_native_client_ids(req, &logical, &mono)
        } else {
            rt.core_mut().rotate_native_client_ids(req, &logical, &mono)
        }
    } else {
        rt.core_mut().reserve_native_client_ids(req, &logical, &mono)
    }
}

pub(super) fn seal(rt: &mut Runtime, anchor: Digest, row: &DomainEvent) -> Result<u64> {
    let path = rt.config.status_file.with_extension("epoch");
    let old = jsonutil::load(&path)?;
    let fence = old.get(FIELD).ok_or_else(invalid)?;
    let epoch = rt.config.epoch_record(rt.restore.epoch).set(OWNER, identity(&rt.config)?.pin());
    if rt.core().client_range_head() != Some(row) || row.stream_epoch != rt.restore.epoch
        || row.sequence > rt.journal.durable_prefix()
        || row.payload.str_field("recovery_anchor")? != anchor.hex()
        || old != epoch.clone().set(FIELD, fence.clone())
    {
        return Err(invalid());
    }
    if !verified_pin(rt.core(), fence, row)? || row.payload.str_field("format")? != wire_format(&rt.config)? {
        return Err(invalid());
    }
    let end = row.payload.uint_field("end_exclusive")?;
    // A sender cannot observe this range until both independent records
    // are durable. Either failure leaves the allocation path fenced.
    rt.config.binance.as_ref().ok_or_else(invalid)?.client_frontier(&rt.config, rt.core(), true)?;
    jsonutil::save_durable(&path, &epoch.set(FIELD, marker(row)))?;
    rt.core_mut().confirm_native_client_ids(row)?;
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_long_prefix_requires_explicit_finite_decimal() {
        let decimal = Json::str("DECIMAL");
        assert_eq!(encoding(25, None).unwrap(), ClientIdFormat::TaggedV1);
        assert!(encoding(25, Some(&decimal)).is_err());
        assert!(encoding(31, Some(&decimal)).is_err());
        for (width, bound) in [(32, 1000), (33, 100), (34, 10)] {
            assert!(encoding(width, None).is_err());
            assert!(encoding(width, Some(&Json::str("TAGGED_V1"))).is_err());
            let chosen = encoding(width, Some(&decimal)).unwrap();
            assert_eq!(chosen, ClientIdFormat::Decimal);
            assert_eq!(space(chosen, width), Some(bound));
            assert!(block(bound) > 1 && 2 * block(bound) < bound);
        }
        assert!(encoding(35, Some(&decimal)).is_err());
        assert!(encoding(36, None).is_err());
    }
}
