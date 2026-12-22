//! Private operator review of exact capital commands. The account Service owns the
//! grant, balances, remaining authority and submission receipts in its Journal.
use super::{
    CONFIGURED, Reference, Store, error, fields, object, parse, revision, slot_list, storage,
    string,
};
use crate::control_client::{self, ControlClientConfig};
use crate::jsonutil;
use crate::service::{OpeningBook, ServiceConfig};
use myrmeon_core::capital::{CapitalAccountLiability, CapitalAction, CapitalCommand, CapitalGrant};
use myrmeon_core::error::Result;
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{Digest, Mode, Product};
use myrmeon_core::json::Json;
use myrmeon_platform::clock::boot_namespace;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;
use zeroize::Zeroizing;

const REVIEW_SCHEMA: &str = "myrmeon-capital-operator-review/2";
const MAX_REVIEW_BYTES: u64 = 256 * 1024;
const MAX_MEMBERS: usize = 32;

struct Identity {
    owner: Digest,
    binding: Digest,
    venue_account: Digest,
    revision: Option<i64>,
}

fn identity(store: &Store, lane: &ServiceConfig, revoke: bool) -> Result<Identity> {
    if lane.mode == Mode::Paper {
        let binding = lane.paper_service_digest.ok_or_else(|| error("PAPER_CAPITAL_OWNER_REQUIRED"))?;
        let owner = Digest::of_json(&Json::array(vec![Json::str("PAPER"), Json::str(&lane.timeline),
            Json::str(&lane.risk_domain), Json::str(&lane.account)]));
        return Ok(Identity { owner, binding, venue_account: owner, revision: None });
    }
    if lane.opening_book.is_none() {
        return Err(error("CAPITAL_ACCOUNT_OWNER_REQUIRED"));
    }
    #[cfg(feature = "capital-controlled-fixtures")]
    if lane.mode == Mode::LiveControlled {
        let (binding, _) = lane.capital_fixture.as_ref().ok_or_else(|| error("CAPITAL_CONTROLLED_AUTHORITY_REQUIRED"))?;
        let revision = match lane.live_credential_ref() {
            Some(reference) if reference.id == lane.account => reference.revision,
            Some(_) => return Err(error("CREDENTIAL_ACCOUNT_MISMATCH")),
            None => 1, // Legacy loopback fixtures may have only fixture_credentials.
        };
        return Ok(Identity { owner: Reference::live_owner(lane), binding: *binding, revision: Some(revision),
            venue_account: Digest::of_json(&Json::array(vec![Json::str(&lane.venue_name), Json::str(lane.product.as_str()), Json::str(&lane.account)])) });
    }
    if lane.mode != Mode::Live {
        return Err(error("LIVE_CAPITAL_MANAGEMENT_NOT_ENABLED"));
    }
    let reference = lane
        .live_credential_ref()
        .ok_or_else(|| error("LIVE_CONFIG_REQUIRED"))?;
    let baseline = lane
        .live_config_digest
        .ok_or_else(|| error("LIVE_CONFIG_REQUIRED"))?;
    let owner = Reference::live_owner(lane);
    if reference.id != lane.account {
        return Err(error("CREDENTIAL_ACCOUNT_MISMATCH"));
    }
    let catalogue = store.read()?;
    let row = catalogue
        .rows()?
        .get(&reference.id)
        .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    let binding = row
        .get("binding")
        .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
    let slot = slot_list(row)?
        .iter()
        .find(|slot| slot.int_field("revision") == Ok(reference.revision))
        .ok_or_else(|| error("STALE_CREDENTIAL_REVISION"))?;
    if string(binding, "environment")? != "LIVE"
        || string(binding, "venue")? != lane.venue_name
        || string(binding, "product")? != lane.product.as_str()
        || row.str_field("owner") != Ok(owner.hex().as_str())
        || row.str_field("live_origin").is_err()
        || lane.live_desk_owner() && (slot.bool_field("used") != Ok(true)
            || lane.live_opening_digest.is_none_or(|d| row.str_field("live_origin") != Ok(d.hex().as_str())))
        || slot.str_field("approved_lane_sha256") != Ok(baseline.hex().as_str())
        || slot.int_field("last_verified_at_ns").is_err()
        || (!revoke
            && (revision(row, "revision")? != reference.revision
                || string(row, "state")? != CONFIGURED))
    {
        return Err(error("LIVE_CAPITAL_CREDENTIAL_OWNER_MISMATCH"));
    }
    Ok(Identity {
        owner,
        revision: Some(reference.revision),
        venue_account: Digest::of_json(&Json::array(vec![
            Json::str(&lane.venue_name),
            Json::str(lane.product.as_str()),
            Json::str(string(binding, "account_scope")?),
        ])),
        binding: Digest::of_json(&Json::array(vec![
            Json::str(&reference.id),
            Json::int(reference.revision),
            binding.clone(),
            Json::str(owner.hex()),
            Json::str(baseline.hex()),
            Json::str(string(row, "live_origin")?),
        ])),
    })
}

pub(crate) fn capital_credential_binding(lane: &ServiceConfig) -> Result<Digest> {
    capital_credential_binding_in(&Store::local()?, lane)
}

pub(super) fn capital_credential_binding_in(store: &Store, lane: &ServiceConfig) -> Result<Digest> {
    Ok(identity(store, lane, false)?.binding)
}

fn reviews(store: &Store) -> Result<Json> {
    load_reviews(store).map(|(_, value)| value)
}

fn load_reviews(store: &Store) -> Result<(std::path::PathBuf, Json)> {
    let versioned = store.path.join("capital-reviews-v2.sec");
    if versioned.try_exists().map_err(|_| error("CAPITAL_OPERATOR_REVIEW_UNREADABLE"))? {
        return read_reviews(&versioned).map(|row| (versioned, row));
    }
    let path = store.path.join("capital-reviews.sec");
    let value = read_reviews(&path)?;
    if value.str_field("schema") == Ok("myrmeon-capital-operator-review/1") {
        if store.read()?.0.0.get("retired").and_then(Json::as_object).is_none_or(|rows| rows.is_empty()) {
            return Err(error("REINITIALIZE_REQUIRED: retired capital reviews"));
        }
        return read_reviews(&versioned).map(|row| (versioned, row));
    }
    Ok((path, value))
}

fn read_reviews(path: &Path) -> Result<Json> {
    let value = match storage::read(&path) {
        Ok(bytes) => parse(&bytes)?.0.clone(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Json::object()
                .set("schema", Json::str(REVIEW_SCHEMA))
                .set("batches", Json::object())
                .set("generations", Json::object())
                .set("commands", Json::object()));
        }
        Err(_) => return Err(error("CAPITAL_OPERATOR_REVIEW_UNREADABLE")),
    };
    if value.str_field("schema") != Ok(REVIEW_SCHEMA)
        && !(path.ends_with("capital-reviews.sec") && value.str_field("schema") == Ok("myrmeon-capital-operator-review/1")) {
        return Err(error("CAPITAL_OPERATOR_REVIEW_INVALID"));
    }
    Ok(value)
}

fn review_key(owner: Digest, command_id: &str) -> String {
    Digest::of_json(&Json::array(vec![
        Json::str(owner.hex()),
        Json::str(command_id),
    ]))
    .hex()
}

fn proof(binding: Digest, request: &Json) -> Json {
    Json::str(
        Digest::of_json(&Json::array(vec![
            Json::str(binding.hex()),
            request.clone(),
        ]))
        .hex(),
    )
}

fn exact_review(reviewed: &Json, identity: &Identity, command_id: &str, request: &Json) -> bool {
    let key = review_key(identity.owner, command_id);
    let active = reviewed.get("retired").is_none_or(|rows| {
        rows.as_object().is_some_and(|retired| !retired.contains_key(&key))
    });
    active && reviewed.get("commands").and_then(|commands| commands.get(&key))
        == Some(&proof(identity.binding, request))
}

pub(crate) fn verify_capital_operator(
    lane: &ServiceConfig,
    action: &str,
    command_id: &str,
    request: &Json,
) -> Result<Digest> {
    if !matches!(action, "AUTHORIZE" | "REVOKE" | "EXIT_PRINCIPAL")
        || request.str_field("action") != Ok(action)
        || request.str_field("command_id") != Ok(command_id)
    {
        return Err(error("CAPITAL_OPERATOR_REVIEW_REQUIRED"));
    }
    let store = Store::local()?;
    let identity = identity(&store, lane, action == "REVOKE")?;
    if !exact_review(&reviews(&store)?, &identity, command_id, request) {
        return Err(error("CAPITAL_OPERATOR_REVIEW_REQUIRED"));
    }
    Ok(identity.binding)
}

struct Member {
    client: ControlClientConfig,
    identity: Identity,
    account: String,
    asset: String,
    timeline: String,
    principal: String,
    request: Json,
}

fn member(store: &Store, entry: &Json, expected: &str) -> Result<Member> {
    let paper_review = entry.get("paper_service_sha256").is_some();
    let mut names = vec!["service_config", "control_config", "account_id",
        if paper_review { "paper_service_sha256" } else { "credential_revision" },
        "venue", "product", "instrument", "asset", "principal", "request"];
    let reviewed = entry.get("reviewed_desk_binding");
    if reviewed.is_some() {
        names.push("reviewed_desk_binding");
    }
    fields(entry, &names)?;
    let service = Path::new(string(entry, "service_config")?);
    let control = Path::new(string(entry, "control_config")?);
    if !service.is_absolute() || !control.is_absolute() {
        return Err(error("CAPITAL_ABSOLUTE_CONFIG_PATHS_REQUIRED"));
    }
    let lane = ServiceConfig::load(service)?;
    let control_doc = jsonutil::load(control)?;
    let client = ControlClientConfig::from_document(&control_doc)?;
    let identity = identity(store, &lane, expected == "REVOKE")?;
    if paper_review != (lane.mode == Mode::Paper) {
        return Err(error("CAPITAL_REVIEW_LANE_BINDING_MISMATCH"));
    }
    if paper_review {
        let principal = entry.str_field("principal")?;
        if std::env::var_os("MYRMEON_AGENT_CONTROL").is_some()
            || std::env::var_os("MYRMEON_MCP_CAPITAL_CAPABILITY_FILE").is_some()
            || !matches!(expected, "AUTHORIZE" | "REVOKE")
            || entry.str_field("paper_service_sha256")? != identity.binding.hex()
            || control_doc.str_field("principal")? != principal
            || lane.strategy_management.as_ref().is_none_or(|m| m.str_field("principal") != Ok(principal))
        {
            return Err(error("PAPER_CAPITAL_OPERATOR_REQUIRED"));
        }
    }
    if string(entry, "account_id")? != lane.account
        || !paper_review && Some(revision(entry, "credential_revision")?) != identity.revision
        || string(entry, "venue")? != lane.venue_name
        || string(entry, "product")? != lane.product.as_str()
        || string(entry, "instrument")? != lane.instrument
        || string(entry, "asset")? != lane.quote
        || client.mode != lane.mode
        || client.scope != lane.scope.as_str()
        || client.addr != lane.bind
        || control_doc.str_field("timeline")? != lane.timeline
        || client.boot_file != lane.boot_file
        || client.token != lane.token
        || client.control_token != lane.control_token
    {
        return Err(error("CAPITAL_REVIEW_LANE_BINDING_MISMATCH"));
    }
    let principal = string(entry, "principal")?;
    if principal.is_empty()
        || principal.len() > 128
        || !principal.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(error("CAPITAL_REVIEW_INVALID_PRINCIPAL"));
    }
    let mut request = entry
        .get("request")
        .ok_or_else(|| error("CAPITAL_REVIEW_COMMAND_REQUIRED"))?
        .clone();
    if request.str_field("action")? != expected {
        return Err(error("CAPITAL_REVIEW_ACTION_MISMATCH"));
    }
    if expected == "AUTHORIZE" {
        if request.get("credential_binding").is_some() || request.get("principal").is_some() {
            return Err(error("CAPITAL_REVIEW_NATIVE_BINDING_REQUIRED"));
        }
        request = request
            .set("credential_binding", Json::str(identity.binding.hex()))
            .set("principal", Json::str(principal));
        if request.get("instruments").is_none() {
            request = request.set("instruments", Json::array(vec![Json::str(&lane.instrument)]));
        }
        let instruments = request.get("instruments").and_then(Json::as_array)
            .filter(|rows| !rows.is_empty() && rows.len() <= 64).ok_or_else(|| error("CAPITAL_REVIEW_INSTRUMENTS_REQUIRED"))?;
        for row in instruments {
            let instrument = row.as_str().ok_or_else(|| error("CAPITAL_REVIEW_INSTRUMENT_OUTSIDE_LANE"))?;
            if instrument == lane.instrument || lane.spot_instruments.contains_key(instrument) {
                continue;
            }
            if lane.product != Product::PredictionClaim || !lane.live_desk_owner()
                || principal != "private-operator" || reviewed.and_then(Json::as_str) != Some(identity.binding.hex().as_str())
            {
                return Err(error("CAPITAL_REVIEW_INSTRUMENT_OUTSIDE_LANE"));
            }
            let boot = boot_namespace(&client.boot_file).map_err(|_| error("CAPITAL_CONTROL_BOOT_UNAVAILABLE"))?;
            let query = Json::object().set("action", Json::str("STATUS")).set("claim_instrument", row.clone());
            let status = control_client::capital(&client, &boot, principal, &query)?;
            if status.get("registered_claim").is_none() || status.str_field("desk_binding")? != identity.binding.hex() {
                return Err(error("CAPITAL_REVIEW_INSTRUMENT_OUTSIDE_LANE"));
            }
        }
    }
    let command = CapitalCommand::from_json(&request)?;
    // Require the original private owner's evidence again under the review lock.
    // It is a comparison only. The native catalogue supplies the actual binding.
    let live_desk = lane.live_desk_owner();
    if live_desk && (reviewed.and_then(Json::as_str) != Some(identity.binding.hex().as_str())
        || principal != "private-operator" || control_doc.str_field("principal")? != principal
        || std::env::var_os("MYRMEON_AGENT_CONTROL").is_some()
        || std::env::var_os("MYRMEON_MCP_CAPITAL_CAPABILITY_FILE").is_some()
        || std::env::var_os("MYRMEON_OPERATOR_ROOT").is_some())
        || !live_desk && reviewed.is_some()
    {
        return Err(error("DESK_CAPITAL_OPERATOR_REVIEW_REQUIRED"));
    }
    if matches!(command.action, CapitalAction::ExitPrincipal { .. })
        && (command.to_json() != request || principal != "private-operator"
            || !(lane.mode == Mode::LiveControlled || live_desk) || !lane.has_manual_book()
            || lane.live_credential_ref().is_none())
    {
        return Err(error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED"));
    }
    if let CapitalAction::Authorize(grant) = &command.action {
        if paper_review && (grant.generation != 1 || grant.desk_source.is_some()
            || grant.task_limits.values().any(|task| task.allow_additional_principal))
        {
            return Err(error("PAPER_CAPITAL_INITIAL_GRANT_REQUIRED"));
        }
        if grant.desk_source.is_some()
            && (!lane.accepts_principal_grant(grant) || lane.live_credential_ref().is_none())
        {
            return Err(error("DESK_CAPITAL_NOT_ENABLED"));
        }
        if lane.opening_book == Some(OpeningBook::DeskTickets) && grant.desk_source.is_none() {
            return Err(error("DESK_CAPITAL_SOURCE_REQUIRED"));
        }
        grant.validate_new_principal_limits(lane.capital.cap)?;
        match (lane.product, grant.account_liability) {
            (Product::Perpetual, CapitalAccountLiability::AllocatedCapital) => {
                return Err(error("CAPITAL_USDM_FULL_WALLET_APPROVAL_REQUIRED"));
            }
            (Product::Perpetual, CapitalAccountLiability::FullUsdMWallet)
            | (_, CapitalAccountLiability::AllocatedCapital) => {}
            (_, CapitalAccountLiability::FullUsdMWallet) => {
                return Err(error("CAPITAL_USDM_WALLET_APPROVAL_PRODUCT_MISMATCH"));
            }
        }
    }
    Ok(Member {
        client,
        identity,
        account: lane.account,
        asset: lane.quote,
        timeline: lane.timeline,
        principal: principal.into(),
        request,
    })
}

fn validate_batch(entries: &[Member], limits: &Json, batch_id: &str) -> Result<(i64, Digest)> {
    let limits = limits
        .as_object()
        .ok_or_else(|| error("CAPITAL_REVIEW_ASSET_LIMITS_REQUIRED"))?;
    let mut actual = BTreeMap::<&str, Cash>::new();
    let mut accounts = BTreeSet::new();
    let mut shares = Vec::with_capacity(entries.len());
    let first = entries
        .first()
        .ok_or_else(|| error("CAPITAL_REVIEW_LANES_REQUIRED"))?;
    let generation = first.request.int_field("grant_generation")?;
    for entry in entries {
        if entry.client.mode == Mode::Paper && entries.len() != 1 {
            return Err(error("PAPER_CAPITAL_SINGLE_ACCOUNT_REQUIRED"));
        }
        if entry.client.mode == Mode::Live && entry.request.get("principal_source").is_some()
            && entries.len() != 1
        {
            return Err(error("DESK_CAPITAL_SINGLE_ACCOUNT_REQUIRED"));
        }
        if !accounts.insert(entry.identity.venue_account)
            || entry.request.str_field("grant_id")? != batch_id
        {
            return Err(error(
                "CAPITAL_REVIEW_DUPLICATE_ACCOUNT_OR_GRANT_ID_MISMATCH",
            ));
        }
        if entry.request.int_field("grant_generation")? != generation {
            return Err(error("CAPITAL_REVIEW_BATCH_GENERATION_MISMATCH"));
        }
        let share = Cash::parse(entry.request.str_field("principal_limit")?)?;
        let total = actual.entry(&entry.asset).or_insert(Cash::ZERO);
        *total = total.checked_add(share)?;
        shares.push(Json::array(vec![
            Json::str(entry.identity.binding.hex()),
            Json::str(&entry.asset),
            Json::str(share.to_canonical()),
        ]));
    }
    if limits.len() != actual.len() {
        return Err(error("CAPITAL_REVIEW_ASSET_LIMITS_MISMATCH"));
    }
    let mut canonical_limits = Json::object();
    for (asset, total) in actual {
        let limit = limits
            .get(asset)
            .and_then(Json::as_str)
            .ok_or_else(|| error("CAPITAL_REVIEW_ASSET_LIMITS_MISMATCH"))?;
        let limit = Cash::parse(limit)?;
        if total > limit {
            return Err(error("CAPITAL_REVIEW_TOTAL_EXCEEDS_ASSET_LIMIT"));
        }
        canonical_limits = canonical_limits.set(asset, Json::str(limit.to_canonical()));
    }
    shares.sort_by_key(Json::canonical_string);
    // A single desk owner signs the exact limits in each generation. Keep
    // that owner immutable across budget changes. Multi-owner batches still
    // need their original per-owner shares and aggregate asset limits.
    let envelope = if entries.len() == 1 && first.request.get("principal_source").is_some() {
        Digest::of_json(&Json::array(vec![
            Json::str("desk"), Json::str(first.identity.binding.hex()), Json::str(&first.asset),
        ]))
    } else {
        Digest::of_json(&Json::array(vec![canonical_limits, Json::array(shares)]))
    };
    Ok((generation, envelope))
}

fn record_exact(entries: &mut BTreeMap<String, Json>, key: String, value: Json) -> Result<()> {
    if let Some(previous) = entries.get(&key) {
        if *previous != value {
            return Err(error("CAPITAL_OPERATOR_REVIEW_ID_CONFLICT"));
        }
    } else {
        entries.insert(key, value);
    }
    Ok(())
}

fn generation_key(batch_id: &str, generation: i64) -> String {
    Digest::of_json(&Json::array(vec![
        Json::str(batch_id),
        Json::int(generation),
    ]))
    .hex()
}

fn record_batch(
    document: &mut BTreeMap<String, Json>,
    entries: &[Member],
    batch_id: &str,
    generation: i64,
    envelope: Digest,
) -> Result<()> {
    let batches = document
        .get_mut("batches")
        .ok_or_else(|| error("CAPITAL_OPERATOR_REVIEW_INVALID"))?;
    record_exact(object(batches)?, batch_id.into(), Json::str(envelope.hex()))?;
    let generations = document
        .get_mut("generations")
        .ok_or_else(|| error("CAPITAL_OPERATOR_REVIEW_INVALID"))?;
    let generations = object(generations)?;
    if generation > 1 && !generations.contains_key(&generation_key(batch_id, generation - 1)) {
        return Err(error("CAPITAL_OPERATOR_PREVIOUS_GENERATION_REQUIRED"));
    }
    let key = generation_key(batch_id, generation);
    if !generations.contains_key(&key) {
        let now_ms = jsonutil::now_ns() / 1_000_000;
        for entry in entries {
            if entry.request.int_field("expires_at_ms")? <= now_ms {
                return Err(error("CAPITAL_OPERATOR_GRANT_ALREADY_EXPIRED"));
            }
        }
    }
    let mut members = entries
        .iter()
        .map(|entry| proof(entry.identity.binding, &entry.request))
        .collect::<Vec<_>>();
    members.sort_by_key(Json::canonical_string);
    record_exact(
        generations,
        key,
        Json::str(Digest::of_json(&Json::array(members)).hex()),
    )
}

// One explicit renewal review can replace an expired, uninstalled review.
// Do not hold the catalogue lock over control IPC. Re-read the member under
// the lock and bind this result to the same exact, credential-bound request.
struct Replacement {
    proposed: Json,
    previous: Json,
}

fn expired_request(entry: &Member, expired: &Json) -> Result<Json> {
    if expired.get("request").is_some() {
        fields(expired, &["command_id", "expires_at_ms", "request"])?;
    } else {
        fields(expired, &["command_id", "expires_at_ms"])?;
    }
    let invalid = || error("CAPITAL_EXPIRED_RENEWAL_NOT_PROVEN");
    let original_id = expired.str_field("command_id")?;
    let until = expired.int_field("expires_at_ms")?;
    // A rejected historical approval can itself have invalid terms, such
    // as a missing source. It may prove the old receipt, never the new terms.
    let previous = if let Some(raw) = expired.get("request") {
        if raw.str_field("action")? != "AUTHORIZE"
            || raw.str_field("command_id")? != original_id
            || raw.int_field("expires_at_ms")? != until
            || raw.str_field("grant_id")? != entry.request.str_field("grant_id")?
            || raw.int_field("grant_generation")? != entry.request.int_field("grant_generation")?
            || raw.get("credential_binding").is_some() || raw.get("principal").is_some()
        {
            return Err(invalid());
        }
        raw.clone().set("principal", Json::str(&entry.principal))
            .set("credential_binding", Json::str(entry.identity.binding.hex()))
    } else {
        entry.request.clone().set("command_id", Json::str(original_id))
            .set("expires_at_ms", Json::int(until))
    };
    Ok(previous)
}

fn check_replacement(entry: &Member, expired: &Json, status: &Json, now: i64) -> Result<Replacement> {
    let previous = expired_request(entry, expired)?;
    let invalid = || error("CAPITAL_EXPIRED_RENEWAL_NOT_PROVEN");
    let original_id = previous.str_field("command_id")?;
    let until = previous.int_field("expires_at_ms")?;
    let next = CapitalCommand::from_json(&entry.request)?;
    if next.command_id == original_id || next.grant_ref().generation < 2 || until <= 0 || until > now
        || entry.request.int_field("expires_at_ms")? <= now || status.str_field("status")? != "OK"
    {
        return Err(invalid());
    }
    // The lost request proves only the previous review. Its replacement
    // must independently fit the current durable grant and retained charges.
    validate_renewal(entry, status)?;
    // Non-desk approvals still require an exact extension of the old terms.
    if let CapitalAction::Authorize(mut prior) = next.action {
        if prior.desk_source.is_none() {
            let current = status.get("capital").and_then(|v| v.get("grant")).ok_or_else(invalid)?;
            let expiry = current.uint_field("expires_at_ms")?;
            if prior.expires_at_ms <= expiry { return Err(invalid()); }
            prior.grant.generation -= 1;
            prior.expires_at_ms = expiry;
            if current != &prior.to_json() { return Err(invalid()); }
        }
    }
    Ok(Replacement { proposed: proof(entry.identity.binding, &entry.request), previous })
}

// Check immutable source terms and existing task commitments before reserving
// a review generation. The owner repeats economic admission at posting time.
fn validate_renewal(entry: &Member, status: &Json) -> Result<()> {
    let denied = || error("CAPITAL_RENEWAL_REVIEW_REQUIRED");
    let capital = status.get("capital").ok_or_else(denied)?;
    let current = capital.get("grant").ok_or_else(denied)?;
    let CapitalAction::Authorize(next) = CapitalCommand::from_json(&entry.request)?.action else {
        return Err(denied());
    };
    if status.str_field("status")? != "OK" || capital.str_field("projection")? != "DURABLE"
        || capital.get("pending") != Some(&Json::Null)
        || current.bool_field("revoked")?
        || current.str_field("grant_id")? != next.grant_id
        || current.uint_field::<u64>("grant_generation")?.checked_add(1) != Some(next.generation)
        || current.str_field("credential_binding")? != next.credential_binding.hex()
        || current.str_field("principal")? != next.principal
        || next.desk_source.is_none() && current.get("principal_source") != entry.request.get("principal_source")
        || current.get("account_liability") != entry.request.get("account_liability")
        || Cash::parse(capital.str_field("allocated_principal")?)? > next.principal_limit
    {
        return Err(denied());
    }
    let committed = capital.get("task_committed").and_then(Json::as_object).ok_or_else(denied)?;
    for (task, raw) in committed {
        let amount = Cash::parse(raw.as_str().ok_or_else(denied)?)?;
        if amount.is_negative() || amount.is_positive()
            && next.task_limits.get(task).is_none_or(|limit| amount > limit.max_principal)
        {
            return Err(denied());
        }
    }
    if next.desk_source.is_some() {
        let previous = CapitalGrant::read(current)?;
        if entry.client.mode == Mode::Live && status.str_field("desk_binding")? != entry.identity.binding.hex()
            || previous.to_json() != *current
            || entry.request.int_field("expires_at_ms")? <= jsonutil::now_ns() / 1_000_000
            || capital.bool_field("grant_expired")? && next.expires_at_ms <= previous.expires_at_ms
        {
            return Err(denied());
        }
        if capital.bool_field("grant_expired")? {
            previous.validate_expired_renewal(&next)?;
        } else {
            previous.validate_renewal(&next)?;
        }
    }
    Ok(())
}

fn owner_status(entry: &Member, generation: i64) -> Result<Json> {
    let boot = boot_namespace(&entry.client.boot_file)
        .map_err(|_| error("CAPITAL_CONTROL_BOOT_UNAVAILABLE"))?;
    let id = entry.request.str_field("command_id")?;
    let query = Json::object().set("action", Json::str("STATUS"))
        .set("grant_id", Json::str(entry.request.str_field("grant_id")?))
        .set("grant_generation", Json::int(generation))
        .set("review_command_id", Json::str(id));
    let status = control_client::capital(&entry.client, &boot, &entry.principal, &query)?;
    if status.str_field("reason") == Ok("CAPITAL_COMMAND_ID_ALREADY_USED") {
        return Err(error("CAPITAL_COMMAND_ID_ALREADY_USED"));
    }
    // An older owner may ignore the field. Absence is not a positive answer.
    if status.str_field("available_command_id") != Ok(id) {
        return Err(error("CAPITAL_COMMAND_ID_NOT_CONFIRMED"));
    }
    Ok(status)
}

// An exit has no new grant. Bind one command to the original account's
// current evidence. Only the owner can determine the actual movable amount.
fn inspect_exit(store: &Store, document: &Json) -> Result<Vec<Json>> {
    let entry = member(store, document, "EXIT_PRINCIPAL")?;
    let request = &entry.request;
    if exact_review(&reviews(store)?, &entry.identity, request.str_field("command_id")?, request) {
        return Ok(Vec::new());
    }
    let denied = || error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED");
    let CapitalAction::ExitPrincipal {
        grant, allocation_id, amount, other_cash, financial_revision, expires_at_ms,
    } = CapitalCommand::from_json(request)?.action else { return Err(denied()); };
    let status = owner_status(&entry, request.int_field("grant_generation")?)?;
    let now = u64::try_from(jsonutil::now_ns() / 1_000_000).map_err(|_| denied())?;
    let capital = status.get("capital").ok_or_else(denied)?;
    let current = capital.get("grant").ok_or_else(denied)?;
    let balance = capital.get("source_balance").ok_or_else(denied)?;
    if status.str_field("status")? != "OK" || capital.str_field("projection")? != "DURABLE"
        || entry.client.mode == Mode::Live && status.str_field("desk_binding")? != entry.identity.binding.hex()
        || capital.get("pending") != Some(&Json::Null)
        || current.str_field("grant_id")? != grant.grant_id
        || current.uint_field::<u64>("grant_generation")? != grant.generation
        || current.str_field("principal")? != entry.principal
        || current.str_field("credential_binding")? != entry.identity.binding.hex()
        || current.get("principal_source").and_then(Json::as_object).is_none()
        || (!current.bool_field("revoked")? && !capital.bool_field("grant_expired")?
            && current.uint_field::<u64>("expires_at_ms")? > now)
        || balance.bool_field("funding_evidence_ready")? || !balance.bool_field("exit_evidence_ready")?
        || balance.uint_field::<u64>("financial_revision")? != financial_revision
        || expires_at_ms <= now
        || expires_at_ms - now > CapitalCommand::MAX_EXIT_REVIEW_MS
    {
        return Err(denied());
    }
    let book = capital.get("allocations").and_then(Json::as_array).ok_or_else(denied)?
        .iter().find(|b| b.str_field("allocation_id") == Ok(allocation_id.as_str())).ok_or_else(denied)?;
    validate_exit_book(book, financial_revision, amount, other_cash)?;
    Ok(vec![proof(entry.identity.binding, request)])
}

// A withdrawal is independent of the expired strategy's trading limit.
// Bind both amounts to the same durable, flat projection checked by Core.
fn validate_exit_book(book: &Json, financial_revision: u64, amount: Cash, other_cash: Cash) -> Result<()> {
    let denied = || error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED");
    let managed = Cash::parse(book.str_field("managed_principal")?)?;
    let surplus = Cash::parse(book.str_field("surplus")?)?;
    if book.uint_field::<u64>("financial_revision")? != financial_revision
        || book.get("financial_view_unavailable_reason").is_some()
        || amount.is_negative() || amount > managed || other_cash.is_negative() || surplus.is_negative()
        || amount.is_zero() && other_cash.is_zero()
        || other_cash > surplus || amount.is_positive() && other_cash != surplus
        || Cash::parse(book.str_field("free_cash")?)? != managed.checked_add(surplus)?
        || !Cash::parse(book.str_field("deployed_capital")?)?.is_zero()
        || !Cash::parse(book.get("revolving").ok_or_else(denied)?.str_field("deficit")?)?.is_zero()
    {
        return Err(denied());
    }
    Ok(())
}

fn validate_live_desk_opening(entry: &Member, status: &Json) -> Result<()> {
    let denied = || error("DESK_CAPITAL_OPENING_REVIEW_REQUIRED");
    let balance = status.get("source_balance").ok_or_else(denied)?;
    if status.str_field("status")? != "UNBOUND"
        || status.str_field("desk_binding")? != entry.identity.binding.hex()
        || balance.str_field("book")? != "desk-tickets" || balance.str_field("asset")? != entry.asset
        || !balance.bool_field("funding_evidence_ready")? || balance.bool_field("exit_evidence_ready")?
        || balance.int_field("financial_revision")? < 0
        || entry.request.int_field("expires_at_ms")? <= jsonutil::now_ns() / 1_000_000
    {
        return Err(denied());
    }
    Ok(())
}

// Return the exact requests checked outside the edit lock. A concurrent file
// change cannot authorize a different command when members are loaded again.
fn inspect_renewals(store: &Store, document: &Json) -> Result<(Vec<Json>, Option<Replacement>)> {
    let expired = document.get("replace_expired");
    let lanes = document.get("lanes").and_then(Json::as_array)
        .filter(|v| !v.is_empty() && v.len() <= MAX_MEMBERS)
        .ok_or_else(|| error("CAPITAL_REVIEW_LANES_REQUIRED"))?;
    if expired.is_some() && lanes.len() != 1 {
        return Err(error("CAPITAL_SINGLE_RENEWAL_REQUIRED"));
    }
    let mut checked = Vec::new();
    let mut replacement = None;
    for lane in lanes {
        let request = lane.get("request").ok_or_else(|| error("CAPITAL_REVIEW_COMMAND_REQUIRED"))?;
        let initial = request.int_field("grant_generation")? == 1 && expired.is_none();
        if initial && lane.get("reviewed_desk_binding").is_none() { continue; }
        let entry = member(store, lane, "AUTHORIZE")?;
        let reviewed = reviews(store)?;
        if exact_review(&reviewed, &entry.identity, entry.request.str_field("command_id")?, &entry.request) {
            if let Some(old) = expired {
                // The previous replacement may have committed locally before
                // the IPC reply was lost. Require both exact proofs and link.
                let previous = expired_request(&entry, old)?;
                let key = review_key(entry.identity.owner, previous.str_field("command_id")?);
                if reviewed.get("retired").and_then(|rows| rows.get(&key))
                    != Some(&proof(entry.identity.binding, &entry.request))
                    || reviewed.get("commands").and_then(|rows| rows.get(&key))
                        != Some(&proof(entry.identity.binding, &previous))
                {
                    return Err(error("CAPITAL_EXPIRED_RENEWAL_NOT_PROVEN"));
                }
            }
            continue;
        }
        if initial {
            let boot = boot_namespace(&entry.client.boot_file)
                .map_err(|_| error("CAPITAL_CONTROL_BOOT_UNAVAILABLE"))?;
            let query = Json::object().set("action", Json::str("STATUS"));
            let status = control_client::capital(&entry.client, &boot, &entry.principal, &query)?;
            validate_live_desk_opening(&entry, &status)?;
            checked.push(proof(entry.identity.binding, &entry.request));
            continue;
        }
        let status = owner_status(&entry, entry.request.int_field("grant_generation")? - 1)?;
        if let Some(expired) = expired {
            replacement = Some(check_replacement(&entry, expired, &status, jsonutil::now_ns() / 1_000_000)?);
        } else {
            validate_renewal(&entry, &status)?;
        }
        checked.push(proof(entry.identity.binding, &entry.request));
    }
    Ok((checked, replacement))
}

fn retire_expired(reviewed: &mut Json, entries: &[Member], replacement: &Replacement) -> Result<()> {
    let [entry] = entries else { return Err(error("CAPITAL_SINGLE_RENEWAL_REQUIRED")); };
    let original_id = replacement.previous.str_field("command_id")?;
    let key = generation_key(entry.request.str_field("grant_id")?, entry.request.int_field("grant_generation")?);
    let original = proof(entry.identity.binding, &replacement.previous);
    let old_generation = Json::str(Digest::of_json(&Json::array(vec![original])).hex());
    if proof(entry.identity.binding, &entry.request) != replacement.proposed
        || !exact_review(reviewed, &entry.identity, original_id, &replacement.previous)
        || replacement.previous.int_field("expires_at_ms")? > jsonutil::now_ns() / 1_000_000
    {
        return Err(error("CAPITAL_EXPIRED_RENEWAL_NOT_PROVEN"));
    }
    let data = object(reviewed)?;
    let generations = object(data.get_mut("generations").ok_or_else(|| error("CAPITAL_OPERATOR_REVIEW_INVALID"))?)?;
    if generations.get(&key) != Some(&old_generation) {
        return Err(error("CAPITAL_EXPIRED_RENEWAL_NOT_PROVEN"));
    }
    // The original command proof stays immutable. Keep an audit link and
    // fence it off, even if the clock regresses. The replacement and both
    // proofs are committed by one storage::replace after record_batch.
    generations.remove(&key);
    let retired = object(data.entry("retired".into()).or_insert_with(Json::object))?;
    record_exact(retired, review_key(entry.identity.owner, original_id), replacement.proposed.clone())
}

fn record_reviews(
    store: &Store,
    entries: &[Member],
    batch: Option<(&str, i64, Digest)>,
    checked: &[Json],
    replacement: Option<&Replacement>,
) -> Result<()> {
    let (review_path, mut reviewed) = load_reviews(store)?;
    if batch.is_some_and(|(_, generation, _)| generation > 1)
        || entries.iter().any(|entry| entry.request.str_field("action") == Ok("EXIT_PRINCIPAL")
            || entry.client.mode == Mode::Live && entry.request.get("principal_source").is_some())
    {
        for entry in entries {
            if !checked.contains(&proof(entry.identity.binding, &entry.request))
                && !exact_review(&reviewed, &entry.identity, entry.request.str_field("command_id")?, &entry.request)
            {
                return Err(error(if entry.request.str_field("action") == Ok("EXIT_PRINCIPAL") {
                    "DESK_CAPITAL_EXIT_REVIEW_REQUIRED"
                } else if entry.request.int_field("grant_generation") == Ok(1) {
                    "DESK_CAPITAL_OPENING_REVIEW_REQUIRED"
                } else { "CAPITAL_RENEWAL_REVIEW_REQUIRED" }));
            }
        }
    }
    if let Some(prior) = replacement {
        if batch.is_none() { return Err(error("CAPITAL_SINGLE_RENEWAL_REQUIRED")); }
        retire_expired(&mut reviewed, entries, prior)?;
    }
    let document = object(&mut reviewed)?;
    if let Some((batch_id, generation, envelope)) = batch {
        record_batch(document, entries, batch_id, generation, envelope)?;
    }
    let commands = document
        .get_mut("commands")
        .ok_or_else(|| error("CAPITAL_OPERATOR_REVIEW_INVALID"))?;
    for entry in entries {
        let key = review_key(entry.identity.owner, entry.request.str_field("command_id")?);
        record_exact(
            object(commands)?,
            key,
            proof(entry.identity.binding, &entry.request),
        )?;
    }
    storage::replace(
        &review_path,
        Zeroizing::new(reviewed.canonical_bytes()),
    )
    .map_err(|_| error("CAPITAL_OPERATOR_REVIEW_COMMIT_UNCONFIRMED"))
}

/// Review exact grants, revocations or one-time exits in the private local operator CLI.
/// Review storage is atomic across a batch. Dispatch receipts come from each owner.
pub fn capital_operator_command(action: &str, stdin: impl Read) -> Result<Json> {
    let single = match action {
        "exit-principal" => Some("EXIT_PRINCIPAL"),
        "revoke" => Some("REVOKE"),
        "grant" | "delegate" => None,
        _ => return Err(error("UNKNOWN_CAPITAL_OPERATOR_COMMAND")),
    };
    let mut bytes = Zeroizing::new(Vec::new());
    stdin
        .take(MAX_REVIEW_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error("CAPITAL_OPERATOR_STDIN_UNREADABLE"))?;
    if bytes.len() as u64 > MAX_REVIEW_BYTES {
        return Err(error("CAPITAL_OPERATOR_REVIEW_TOO_LARGE"));
    }
    let document = parse(&bytes)?;
    if action == "delegate" {
        fields(&document.0, &["service_config", "capability"])?;
        let path = Path::new(document.0.str_field("service_config")?);
        if !path.is_absolute() { return Err(error("CAPITAL_ABSOLUTE_CONFIG_PATHS_REQUIRED")); }
        let lane = ServiceConfig::load(path)?;
        let requested = document.0.get("capability").ok_or_else(|| error("CAPITAL_CAPABILITY_REQUIRED"))?;
        return super::capital_access::issue(&lane, requested, Store::local);
    }
    let entries = {
        let store = Store::local()?;
        if document.0.get("replace_expired").is_some() {
            if single.is_some() { return Err(error("CAPITAL_SINGLE_RENEWAL_REQUIRED")); }
            fields(&document.0, &["batch_id", "asset_limits", "lanes", "replace_expired"])?;
        } else if single.is_none() {
            fields(&document.0, &["batch_id", "asset_limits", "lanes"])?;
        }
        let (checked, replacement) = match single {
            Some("EXIT_PRINCIPAL") => (inspect_exit(&store, &document.0)?, None),
            Some(_) => (Vec::new(), None),
            None => inspect_renewals(&store, &document.0)?,
        };
        let _edit = store.edit_lock()?;
        let entries = if let Some(expected) = single {
            vec![member(&store, &document.0, expected)?]
        } else {
            let rows = document
                .0
                .get("lanes")
                .and_then(Json::as_array)
                .filter(|rows| !rows.is_empty() && rows.len() <= MAX_MEMBERS)
                .ok_or_else(|| error("CAPITAL_REVIEW_LANES_REQUIRED"))?;
            rows.iter()
                .map(|row| member(&store, row, "AUTHORIZE"))
                .collect::<Result<Vec<_>>>()?
        };
        let batch = if single.is_some() {
            None
        } else {
            let batch_id = document.0.str_field("batch_id")?;
            let limits = document
                .0
                .get("asset_limits")
                .ok_or_else(|| error("CAPITAL_REVIEW_ASSET_LIMITS_REQUIRED"))?;
            let (generation, envelope) = validate_batch(&entries, limits, batch_id)?;
            Some((batch_id, generation, envelope))
        };
        record_reviews(&store, &entries, batch, &checked, replacement.as_ref())?;
        entries
    };
    let mut complete = true;
    let mut members = Vec::with_capacity(entries.len());
    for entry in entries {
        let boot = boot_namespace(&entry.client.boot_file)
            .map_err(|_| error("CAPITAL_CONTROL_BOOT_UNAVAILABLE"));
        let result = boot.and_then(|boot| {
            control_client::capital(&entry.client, &boot, &entry.principal, &entry.request)
        });
        let row = Json::object()
            .set("account_id", Json::str(entry.account))
            .set("asset", Json::str(entry.asset))
            .set("timeline", Json::str(entry.timeline))
            .set("principal", Json::str(entry.principal))
            .set(
                "command_id",
                Json::str(entry.request.str_field("command_id")?),
            )
            .set("grant_id", Json::str(entry.request.str_field("grant_id")?))
            .set(
                "grant_generation",
                Json::int(entry.request.int_field("grant_generation")?),
            );
        members.push(match result {
            Ok(reply) => {
                complete &= reply.str_field("status") == Ok("DURABLE");
                row.set("reply", reply)
            }
            Err(error) => {
                complete = false;
                row.set("error", Json::str(error.to_string()))
            }
        });
    }
    Ok(Json::object()
        .set(
            "status",
            Json::str(if complete { "OK" } else { "INCOMPLETE" }),
        )
        .set("operator_review_recorded", Json::Bool(true))
        .set("members", Json::array(members)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_review_requires_exact_flat_cash_without_inheriting_trading_limits() {
        let book = Json::parse(r#"{"managed_principal":"300","surplus":"50","free_cash":"350",
            "financial_revision":9,"deployed_capital":"0","revolving":{"deficit":"0"}}"#).unwrap();
        let check = |row: &Json, p: &str, extra: &str| {
            validate_exit_book(row, 9, Cash::parse(p).unwrap(), Cash::parse(extra).unwrap())
        };
        check(&book, "0", "1").unwrap();
        check(&book, "1", "50").unwrap();
        check(&book, "300", "50").unwrap();
        for (p, extra) in [("1","0"),("0","51"),("301","0"),("300","49"),("300","51"),("0","0"),("-1","0"),("1","-1")] {
            assert!(check(&book, p, extra).is_err());
        }
        for stale in [
            book.clone().set("financial_revision", Json::int(8)),
            book.clone().set("deployed_capital", Json::str("1")),
            book.clone().set("revolving", Json::object().set("deficit", Json::str("1"))),
            book.clone().set("free_cash", Json::str("349.99999999")),
            book.clone().set("financial_view_unavailable_reason", Json::str("pending")),
        ] {
            assert!(check(&stale, "300", "50").is_err());
        }
        let surplus_only = book.set("managed_principal", Json::str("0")).set("free_cash", Json::str("50"));
        check(&surplus_only, "0", "50").unwrap();
    }

    #[test]
    fn retired_operator_reviews_require_reset_and_are_unchanged() {
        let store = Store { path: std::env::temp_dir().join(format!(
            "myrmeon-old-review-{}-{}", std::process::id(), jsonutil::now_ns())) };
        let _edit = store.edit_lock().unwrap();
        let path = store.path.join("capital-reviews.sec");
        let retired = Json::object().set("schema", Json::str("myrmeon-capital-operator-review/1"));
        storage::replace(&path, Zeroizing::new(retired.canonical_bytes())).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(reviews(&store).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut catalogue = store.read().unwrap();
        catalogue.0.0 = catalogue.0.0.clone().set("retired",Json::object().set("wallet:1",Json::object()));
        store.save(&catalogue).unwrap();
        let (next, empty) = load_reviews(&store).unwrap();
        assert_ne!(next, path);
        assert_eq!(empty.str_field("schema"), Ok(REVIEW_SCHEMA));
        assert!(empty.get("commands").unwrap().as_object().unwrap().is_empty());
        storage::replace(&next,Zeroizing::new(empty.canonical_bytes())).unwrap();
        assert_eq!(reviews(&store).unwrap(), empty);
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn live_desk_requires_the_approved_opening_and_independent_private_binding() {
        use crate::credentials::{authorize_live, tests::account_compatibility::{fixture, load, personal}};
        // Same catalogue path as a real Live review, with synthetic material only.
        // No native transport, service process, connection or account read.
        let (store, request) = fixture();
        let service = personal();
        let lane = load(&store, &service).unwrap();
        assert!(identity(&store, &lane, false).is_err());
        authorize_live(&store, &request, &lane).unwrap();
        let digest = Digest::of_json(&service);
        let lease = lane.live_credential_ref().unwrap().load_in(
            &store, "binance", Product::Spot, Reference::live_owner(&lane).hex(), Some(digest),
        ).unwrap();
        lease.confirm("44").unwrap();
        assert!(identity(&store, &lane, false).is_err());
        lease.bind_live_origin(true, lane.live_opening_digest.unwrap()).unwrap();
        drop(lease);
        let binding = identity(&store, &lane, false).unwrap().binding;
        assert_ne!(binding, digest);
        let control = store.path.join("control.json");
        jsonutil::save(&control, &Json::parse(r#"{"control_addr":"127.0.0.1:1111","token":"fixture",
            "control_token":"separate","boot_file":"boot","mode":"LIVE","scope":"binance-BTCUSDT",
            "timeline":"timeline","principal":"private-operator"}"#).unwrap()).unwrap();
        let grant = Json::parse(r#"{"action":"AUTHORIZE","command_id":"first","grant_id":"owner",
            "grant_generation":1,"principal_limit":"50","instruments":["BTCUSDT"],
            "task_limits":{"desktop":{"max_principal":"50","allow_additional_principal":false}},
            "principal_source":{"schema":"myrmeon-desk-principal/1","book":"desk-tickets","venue":"binance",
            "product":"SPOT","mode":"LIVE","account":"example","settlement_asset":"USDT","rule":"REVOLVING",
            "rotation_tasks":[],"strategies_by_task":{"desktop":["A"]}}}"#).unwrap()
            .set("expires_at_ms", Json::int(jsonutil::now_ns() / 1_000_000 + 60000));
        let entry = Json::parse(r#"{"account_id":"example","credential_revision":1,"venue":"binance",
            "product":"SPOT","instrument":"BTCUSDT","asset":"USDT","principal":"private-operator"}"#).unwrap()
            .set("service_config", request.get("service_config").unwrap().clone())
            .set("control_config", Json::str(control.to_str().unwrap()))
            .set("request", grant.clone());
        assert!(member(&store, &entry, "AUTHORIZE").is_err());
        let entry = entry.set("reviewed_desk_binding", Json::str(binding.hex()));
        for wrong in [
            entry.clone().set("reviewed_desk_binding", Json::str(digest.hex())),
            entry.clone().set("principal", Json::str("other")),
            entry.clone().set("credential_revision", Json::int(2)),
            entry.clone().set("request", grant.clone().set("max_reinvest_bps", Json::int(1))),
            entry.clone().set("request", grant.clone().set("principal_source",
                grant.get("principal_source").unwrap().clone().set("mode", Json::str("LIVE_CONTROLLED")))),
            entry.clone().set("request", grant.clone().set("credential_binding", Json::str(binding.hex()))),
        ] {
            assert!(member(&store, &wrong, "AUTHORIZE").is_err());
        }
        let original = member(&store, &entry, "AUTHORIZE").unwrap();
        assert_eq!(original.request.str_field("credential_binding").unwrap(), binding.hex());
        let CapitalAction::Authorize(current) = CapitalCommand::from_json(&original.request).unwrap().action
            else { panic!("expected initial grant") };
        let status = Json::parse(r#"{"status":"OK"}"#).unwrap().set("desk_binding", Json::str(binding.hex()))
            .set("capital", Json::parse(r#"{"projection":"DURABLE","pending":null,
                "allocated_principal":"0","task_committed":{},"grant_expired":false}"#).unwrap().set("grant", current.to_json()));
        let renewal = grant.set("command_id", Json::str("renew")).set("grant_generation", Json::int(2))
            .set("expires_at_ms", Json::int(i64::MAX));
        let renew = |request| member(&store, &entry.clone().set("request", request), "AUTHORIZE").unwrap();
        validate_renewal(&renew(renewal.clone()), &status).unwrap();
        validate_renewal(&renew(renewal.set("task_limits", Json::parse(
            r#"{"desktop":{"max_principal":"40","allow_additional_principal":false}}"#).unwrap())), &status).unwrap();
        let revoke = Json::parse(r#"{"action":"REVOKE","command_id":"revoke","grant_id":"owner",
            "grant_generation":1}"#).unwrap();
        member(&store, &entry.clone().set("request", revoke), "REVOKE").unwrap();
        let exit = Json::parse(r#"{"action":"EXIT_PRINCIPAL","command_id":"exit","grant_id":"owner",
            "grant_generation":1,"allocation_id":"a","amount":"50","other_cash":"3","financial_revision":4}"#).unwrap()
            .set("expires_at_ms", Json::int(jsonutil::now_ns() / 1_000_000 + 30000));
        let exit = member(&store, &entry.clone().set("request", exit), "EXIT_PRINCIPAL").unwrap();
        // A valid member alone never authorizes exit. Require the owner's inactive-grant evidence.
        assert!(record_reviews(&store, &[exit], None, &[], None).is_err());
        assert!(!store.path.join("capital-reviews.sec").exists());
        let entries = [original];
        let limits = Json::object().set("USDT", Json::str("50"));
        let (generation, envelope) = validate_batch(&entries, &limits, "owner").unwrap();
        assert!(record_reviews(&store, &entries, Some(("owner", generation, envelope)), &[], None).is_err());
        let opening = Json::parse(r#"{"status":"UNBOUND","source_balance":{"financial_revision":1,
            "book":"desk-tickets","asset":"USDT","funding_evidence_ready":true,"exit_evidence_ready":false}}"#)
            .unwrap().set("desk_binding", Json::str(binding.hex()));
        validate_live_desk_opening(&entries[0], &opening).unwrap();
        assert!(validate_live_desk_opening(&entries[0], &opening.clone().set("source_balance",
            opening.get("source_balance").unwrap().clone().set("funding_evidence_ready", Json::Bool(false)))).is_err());
        let checked = [proof(binding, &entries[0].request)];
        record_reviews(&store, &entries, Some(("owner", generation, envelope)), &checked, None).unwrap();
        assert!(exact_review(&reviews(&store).unwrap(), &entries[0].identity, "first", &entries[0].request));
        load(&store, &service.set("order_deadline_ns", Json::int(500001))).unwrap();
        assert!(member(&store, &entry, "AUTHORIZE").is_err());
    }

    fn sample_member(account: &str, asset: &str, share: &str) -> Member {
        let account_key = Digest::of(account.as_bytes());
        Member {
            client: ControlClientConfig {
                addr: "127.0.0.1:1".into(),
                token: "test".into(),
                control_token: "test".into(),
                boot_file: "boot".into(),
                mode: Mode::Live,
                scope: "test".into(),
            },
            identity: Identity {
                owner: account_key,
                binding: account_key,
                venue_account: account_key,
                revision: Some(1),
            },
            account: account.into(),
            asset: asset.into(),
            timeline: "lane-test".into(),
            principal: "operator-test".into(),
            request: Json::object()
                .set("grant_id", Json::str("batch-1"))
                .set("grant_generation", Json::int(1))
                .set("expires_at_ms", Json::int(i64::MAX))
                .set("principal_limit", Json::str(share)),
        }
    }

    #[test]
    fn capital_review_sums_same_asset_shares_and_requires_separate_asset_limits() {
        let entries = [
            sample_member("one", "USDT", "300"),
            sample_member("two", "USDT", "200.00000001"),
            sample_member("three", "pUSD", "20"),
        ];
        let usdt_too_small = Json::object()
            .set("USDT", Json::str("500"))
            .set("pUSD", Json::str("20"));
        assert!(validate_batch(&entries, &usdt_too_small, "batch-1").is_err());
        let no_pusd = Json::object().set("USDT", Json::str("500.00000001"));
        assert!(validate_batch(&entries, &no_pusd, "batch-1").is_err());
        let both = no_pusd.set("pUSD", Json::str("20"));
        validate_batch(&entries, &both, "batch-1").unwrap();
        let duplicate_account = [
            sample_member("one", "USDT", "50"),
            sample_member("one", "USDT", "50"),
        ];
        assert!(
            validate_batch(
                &duplicate_account,
                &Json::object().set("USDT", Json::str("500")),
                "batch-1"
            )
            .is_err()
        );
    }

    #[test]
    fn capital_review_command_reuse_requires_exact_binding_and_payload() {
        let mut records = BTreeMap::new();
        let command = Json::object().set("grant_id", Json::str("batch-1"));
        let first = sample_member("one", "USDT", "50");
        let other = sample_member("two", "USDT", "50");
        let key = review_key(first.identity.owner, "command-1");
        record_exact(
            &mut records,
            key.clone(),
            proof(first.identity.binding, &command),
        )
        .unwrap();
        record_exact(
            &mut records,
            key.clone(),
            proof(first.identity.binding, &command),
        )
        .unwrap();
        assert!(record_exact(&mut records, key, proof(other.identity.binding, &command)).is_err());
    }

    #[test]
    fn capital_review_renewal_cannot_reassign_shares_across_owners() {
        let limits = Json::object().set("USDT", Json::str("500"));
        let initial = [
            sample_member("one", "USDT", "300"),
            sample_member("two", "USDT", "200"),
        ];
        let (generation, envelope) = validate_batch(&initial, &limits, "batch-1").unwrap();
        let mut store = Json::object()
            .set("batches", Json::object())
            .set("generations", Json::object());
        let document = object(&mut store).unwrap();
        record_batch(document, &initial, "batch-1", generation, envelope).unwrap();

        let following = |shares: [&str; 2]| {
            let mut entries = [
                sample_member("one", "USDT", shares[0]),
                sample_member("two", "USDT", shares[1]),
            ];
            for entry in &mut entries {
                entry.request = entry.request.clone().set("grant_generation", Json::int(2));
            }
            entries
        };
        let changed = following(["200", "300"]);
        let (generation, envelope) = validate_batch(&changed, &limits, "batch-1").unwrap();
        assert!(record_batch(document, &changed, "batch-1", generation, envelope).is_err());

        let exact = following(["300", "200"]);
        let (generation, envelope) = validate_batch(&exact, &limits, "batch-1").unwrap();
        record_batch(document, &exact, "batch-1", generation, envelope).unwrap();
    }
}

#[cfg(all(test, feature = "capital-controlled-fixtures"))]
mod controlled_reviews {
    use super::*;

    fn fixture(label: &str) -> (Store, Json, Json) {
        let dir = std::env::temp_dir().join(format!(
            "myrmeon-review-{label}-{}-{}", std::process::id(), jsonutil::now_ns()
        ));
        let store = Store { path: dir.clone() };
        let _edit = store.edit_lock().unwrap();
        let lane = Json::parse(r#"{
            "mode":"LIVE_CONTROLLED","bind":"127.0.0.1:1111","token":"fixture","control_token":"separate",
            "boot_file":"boot","logical_run":"run","timeline":"timeline","order_deadline_ns":500000,
            "domain":{"venue":"binance","domain_id":"d","risk_domain":"risk","product":"SPOT","instrument":"BTCUSDT","account":"example"},
            "venue":{"adapter":"BINANCE_NATIVE_LOOPBACK","credential_ref":"example","credential_revision":2,"addr":"127.0.0.1:3333","ca_der":"test"},
            "journal":{"addr":"127.0.0.1:2222","token":"test"},"recovery":{},
            "risk_contract_version":"myrmeon-risk/2","client_namespace":"test","base":"BTC","quote":"USDT",
            "fee_bps":10,"balances":{"USDT":"50"},"capital":{"policy":"FIXED_CAPITAL","cap":"50"},
            "limits":{"max_order_notional":"50","min_order_notional":"0","max_in_flight_notional":"50",
            "max_open_orders":1,"price_band_bps":null},"ready_file":"ready","status_file":"status","stop_file":"stop",
            "execution_authorizations":[],"allocations":[{"strategy":"desk-tickets","asset":"USDT","amount":"50"}],
            "execution_risk":{"manual_operator":"private-operator","account_watch":true},
            "account_policy":{"schema":"personal-policy/1","sources":{"capital.cap":"EXPLICIT",
            "max_order_notional":"EXPLICIT","min_order_notional":"EXPLICIT","max_in_flight_notional":"EXPLICIT",
            "max_open_orders":"EXPLICIT","price_band_bps":"EXPLICIT"}}
        }"#).unwrap().set("capital_fixture_authority_dir", Json::str(dir.to_str().unwrap()));
        let control = Json::parse(r#"{"control_addr":"127.0.0.1:1111","token":"fixture","control_token":"separate",
            "boot_file":"boot","mode":"LIVE_CONTROLLED","scope":"binance-BTCUSDT","timeline":"timeline"}"#).unwrap();
        jsonutil::save(&dir.join("lane.json"), &lane).unwrap();
        jsonutil::save(&dir.join("control.json"), &control).unwrap();
        let command = Json::parse(r#"{"command_id":"first","grant_id":"owner","grant_generation":1,"action":"AUTHORIZE",
            "principal_limit":"50","instruments":["BTCUSDT"],
            "task_limits":{"desktop":{"max_principal":"50","allow_additional_principal":false}},
            "principal_source":{"schema":"myrmeon-desk-principal/1","book":"desk-tickets","venue":"binance","product":"SPOT",
            "mode":"LIVE_CONTROLLED","account":"example","settlement_asset":"USDT","rule":"REVOLVING",
            "rotation_tasks":[],"strategies_by_task":{"desktop":["A"]}}}"#).unwrap().set("expires_at_ms", Json::int(i64::MAX));
        let entry = Json::parse(r#"{"account_id":"example","credential_revision":2,"venue":"binance","product":"SPOT",
            "instrument":"BTCUSDT","asset":"USDT","principal":"private-operator"}"#).unwrap()
            .set("service_config", Json::str(dir.join("lane.json").to_str().unwrap()))
            .set("control_config", Json::str(dir.join("control.json").to_str().unwrap()))
            .set("request", command);
        (store, lane, entry)
    }

    fn persist(store: &Store, item: Member) -> Result<()> {
        let limits = Json::object().set("USDT", Json::str("50"));
        let entries = [item];
        let (generation, envelope) = validate_batch(&entries, &limits, "owner")?;
        record_reviews(store, &entries, Some(("owner", generation, envelope)), &[], None)
    }

    #[test]
    fn bad_limits_and_missing_desk_source_do_not_consume_a_generation() {
        let (store, _, entry) = fixture("limits");
        let request = entry.get("request").unwrap().clone();
        let mut missing = request.clone();
        object(&mut missing).unwrap().remove("principal_source");
        for invalid in [
            request.clone().set("principal_limit", Json::str("49")),
            request.clone().set("principal_limit", Json::str("51")),
            missing,
        ] {
            let bad = entry.clone().set("request", invalid);
            assert!(member(&store, &bad, "AUTHORIZE").and_then(|item| persist(&store, item)).is_err());
            assert!(!store.path.join("capital-reviews.sec").exists());
        }
        let item = member(&store, &entry, "AUTHORIZE").unwrap();
        let CapitalAction::Authorize(mut grant) = CapitalCommand::from_json(&item.request).unwrap().action else { unreachable!() };
        grant.principal_limit = Cash::from_raw(10_i128.pow(26) - 1);
        assert!(grant.validate_new_principal_limits(grant.principal_limit).is_err());
        grant.principal_limit = Cash::from_raw(grant.principal_limit.raw() - 1);
        assert!(grant.validate_new_principal_limits(grant.principal_limit).is_ok());
        persist(&store, item).unwrap();
        persist(&store, member(&store, &entry, "AUTHORIZE").unwrap()).unwrap();
    }

    #[test]
    fn owner_renewal_reviews_both_limits_and_preserves_every_commitment() {
        let (store, _, entry) = fixture("budget");
        let prepare = |request| member(&store, &entry.clone().set("request", request), "AUTHORIZE");
        let terms = |n: &str| Json::object().set("desktop", Json::object()
            .set("max_principal", Json::str(n)).set("allow_additional_principal", Json::Bool(false)));
        let first = entry.get("request").unwrap().clone().set("principal_limit", Json::str("40"))
            .set("task_limits", terms("40")).set("expires_at_ms", Json::int(i64::MAX - 1));
        let initial = prepare(first.clone()).unwrap();
        let CapitalAction::Authorize(grant) = CapitalCommand::from_json(&initial.request).unwrap().action
            else { panic!("expected initial grant") };
        let initial = [initial];
        let limits = Json::object().set("USDT", Json::str("40"));
        let (generation, envelope) = validate_batch(&initial, &limits, "owner").unwrap();
        record_reviews(&store, &initial, Some(("owner", generation, envelope)), &[], None).unwrap();
        let capital = Json::parse(r#"{"projection":"DURABLE","pending":null,"grant_expired":false,
            "allocated_principal":"40","task_committed":{"desktop":"40"}}"#).unwrap().set("grant", grant.to_json());
        let status = |projection| Json::object().set("status", Json::str("OK")).set("capital", projection);
        let current = status(capital.clone());
        let next = first.set("command_id", Json::str("review-2")).set("grant_generation", Json::int(2))
            .set("principal_limit", Json::str("50")).set("task_limits", terms("50"));
        validate_renewal(&prepare(next.clone().set("task_limits", terms("40"))).unwrap(), &current).unwrap();
        let shorter = prepare(next.clone().set("expires_at_ms", Json::int(i64::MAX - 2))).unwrap();
        validate_renewal(&shorter, &current).unwrap();
        assert!(validate_renewal(&shorter, &status(capital.clone().set("grant_expired", Json::Bool(true)))).is_err());
        for bad in [
            next.clone().set("expires_at_ms", Json::int(1)),
            next.clone().set("task_limits", terms("39")),
            next.clone().set("task_limits", Json::parse(
                r#"{"desktop":{"max_principal":"50","allow_additional_principal":true}}"#).unwrap()),
            next.clone().set("principal_source", next.get("principal_source").unwrap().clone()
                .set("strategies_by_task", Json::object().set("desktop", Json::array(vec![Json::str("B")])))),
            next.clone().set("principal_limit", Json::str("39")).set("task_limits", terms("39")),
        ] {
            assert!(prepare(bad).and_then(|m| validate_renewal(&m, &current)).is_err());
        }
        let reviewed = prepare(next.clone()).unwrap();
        for blocked in [
            capital.clone().set("grant_expired", Json::Bool(true)),
            capital.clone().set("grant", grant.to_json().set("revoked", Json::Bool(true))),
            capital.clone().set("pending", Json::object()),
            capital.clone().set("projection", Json::str("AWAITING_JOURNAL")),
        ] {
            assert!(validate_renewal(&reviewed, &status(blocked)).is_err());
        }
        validate_renewal(&reviewed, &current).unwrap();
        let approved = [proof(reviewed.identity.binding, &reviewed.request)];
        let entries = [reviewed];
        let limits = Json::object().set("USDT", Json::str("50"));
        let (generation, envelope) = validate_batch(&entries, &limits, "owner").unwrap();
        let batch = Some(("owner", generation, envelope));
        assert!(record_reviews(&store, &entries, batch, &[], None).is_err());
        record_reviews(&store, &entries, batch, &approved, None).unwrap();
        record_reviews(&store, &entries, batch, &[], None).unwrap();
        let CapitalAction::Authorize(updated) = CapitalCommand::from_json(&entries[0].request).unwrap().action
            else { unreachable!() };
        let reduced = next.set("command_id", Json::str("review-3"))
            .set("grant_generation", Json::int(3))
            .set("principal_limit", Json::str("40")).set("task_limits", terms("40"));
        let current = capital.set("grant", updated.to_json());
        validate_renewal(&prepare(reduced.clone()).unwrap(), &status(current.clone())).unwrap();
        let extended = reduced.clone().set("expires_at_ms", Json::int(i64::MAX));
        let with_members = |members: Json| prepare(extended.clone().set("principal_source",
            extended.get("principal_source").unwrap().clone().set("strategies_by_task",
                Json::object().set("desktop", members)))).unwrap();
        let added = with_members(Json::array(vec![Json::str("A"), Json::str("B")]));
        let expired = status(current.clone().set("grant_expired", Json::Bool(true)));
        assert!(validate_renewal(&added, &status(current.clone())).is_err());
        validate_renewal(&added, &expired).unwrap();
        assert!(validate_renewal(&with_members(Json::array(vec![Json::str("B")])), &expired).is_err());
        let renewal = prepare(extended).unwrap();
        validate_renewal(&renewal, &status(current.set("grant_expired", Json::Bool(true)))).unwrap();
        let proof = [proof(renewal.identity.binding, &renewal.request)];
        let entries = [renewal];
        let limits = Json::object().set("USDT", Json::str("40"));
        let (generation, envelope) = validate_batch(&entries, &limits, "owner").unwrap();
        record_reviews(&store, &entries, Some(("owner", generation, envelope)), &proof, None).unwrap();
    }

    #[test]
    fn independent_task_ceilings_can_change_without_moving_existing_charges() {
        let (store, _, entry) = fixture("tasks");
        let prepare = |request| member(&store, &entry.clone().set("request", request), "AUTHORIZE");
        let terms = |a: &str, b: &str| {
            let task = |amount: &str| Json::object().set("max_principal", Json::str(amount))
                .set("allow_additional_principal", Json::Bool(false));
            Json::object().set("one", task(a)).set("two", task(b))
        };
        let first = entry.get("request").unwrap().clone();
        let source = first.get("principal_source").unwrap().clone()
            .set("strategies_by_task", Json::parse(r#"{"one":["A"],"two":["B"]}"#).unwrap());
        let first = first.set("principal_source", source).set("task_limits", terms("30", "20"));
        let initial = prepare(first.clone()).unwrap();
        let CapitalAction::Authorize(grant) = CapitalCommand::from_json(&initial.request).unwrap().action
            else { unreachable!() };
        let current = Json::parse(r#"{"projection":"DURABLE","pending":null,"grant_expired":false,
            "allocated_principal":"25","task_committed":{"one":"20","two":"5"}}"#).unwrap().set("grant", grant.to_json());
        let status = Json::object().set("status", Json::str("OK")).set("capital", current);
        let next = first.set("command_id", Json::str("adjust")).set("grant_generation", Json::int(2));
        for (limit, tasks) in [("50", terms("20", "30")), ("25", terms("20", "5"))] {
            let row = next.clone().set("principal_limit", Json::str(limit)).set("task_limits", tasks);
            validate_renewal(&prepare(row).unwrap(), &status).unwrap();
        }
        for (limit, tasks) in [("24", terms("20", "5")), ("50", terms("19", "31")), ("50", terms("46", "4"))] {
            let row = next.clone().set("principal_limit", Json::str(limit)).set("task_limits", tasks);
            assert!(prepare(row).and_then(|m| validate_renewal(&m, &status)).is_err());
        }
    }

    #[test]
    fn replacing_an_expired_renewal_needs_a_durable_matching_predecessor() {
        let (store, _, entry) = fixture("renewal");
        let base = member(&store, &entry, "AUTHORIZE").unwrap();
        let CapitalAction::Authorize(grant) = CapitalCommand::from_json(&base.request).unwrap().action else {
            unreachable!()
        };
        let current = grant.to_json().set("expires_at_ms", Json::int(80));
        let capital = Json::object().set("projection", Json::str("DURABLE"))
            .set("pending", Json::Null).set("grant", current.clone())
            .set("grant_expired", Json::Bool(true)).set("allocated_principal", Json::str("0"))
            .set("task_committed", Json::object());
        let status = |row| Json::object().set("status", Json::str("OK")).set("capital", row);
        let request = entry.get("request").unwrap().clone()
            .set("command_id", Json::str("new"))
            .set("grant_generation", Json::int(2));
        let candidate = member(&store, &entry.set("request", request), "AUTHORIZE").unwrap();
        let expired = Json::object().set("command_id", Json::str("old"))
            .set("expires_at_ms", Json::int(100));
        for other in [
            capital.clone().set("projection", Json::str("AWAITING_JOURNAL")),
            capital.clone().set("pending", Json::object()),
            capital.clone().set("grant", current.clone().set("revoked", Json::Bool(true))),
            capital.clone().set("grant", current.clone().set("grant_generation", Json::int(2))),
            capital.clone().set("grant", current.clone().set("max_reinvest_bps", Json::int(12))),
            capital.clone().set("grant", current.set("credential_binding", Json::str("other"))),
        ] {
            assert!(check_replacement(&candidate, &expired, &status(other), 100).is_err());
        }
        let snapshot = status(capital);
        assert!(check_replacement(&candidate, &expired, &snapshot, 99).is_err());
        let same_id = expired.clone().set("command_id", Json::str("new"));
        assert!(check_replacement(&candidate, &same_id, &snapshot, 100).is_err());
        let result = check_replacement(&candidate, &expired, &snapshot, 100).unwrap();
        let original = proof(candidate.identity.binding, &result.previous);
        let old_generation = Json::str(Digest::of_json(&Json::array(vec![original.clone()])).hex());
        let key = review_key(candidate.identity.owner, "old");
        let mut reviewed = reviews(&store).unwrap();
        let entries = [candidate];
        assert!(retire_expired(&mut reviewed, &entries, &result).is_err());
        reviewed = reviewed.set("commands", Json::object().set(&key, original.clone()));
        assert!(retire_expired(&mut reviewed, &entries, &result).is_err());
        reviewed = reviewed.set("generations", Json::object()
            .set(generation_key("owner", 2), old_generation));
        assert!(exact_review(&reviewed, &entries[0].identity, "old", &result.previous));
        retire_expired(&mut reviewed, &entries, &result).unwrap();
        assert_eq!(reviewed.get("commands").unwrap().get(&key), Some(&original));
        assert!(!exact_review(&reviewed, &entries[0].identity, "old", &result.previous));
        assert!(retire_expired(&mut reviewed, &entries, &result).is_err());
    }

    #[test]
    fn controlled_desk_uses_the_declared_account_and_revision() {
        let (store, lane, entry) = fixture("revision");
        assert_eq!(member(&store, &entry, "AUTHORIZE").unwrap().identity.revision, Some(2));
        let stale = entry.clone().set("credential_revision", Json::int(1));
        assert!(member(&store, &stale, "AUTHORIZE").is_err());
        let path = store.path.join("lane.json");
        let mut venue = lane.get("venue").unwrap().clone().set("credential_ref", Json::str("other"));
        jsonutil::save(&path, &lane.clone().set("venue", venue.clone())).unwrap();
        assert!(member(&store, &entry, "AUTHORIZE").is_err());
        object(&mut venue).unwrap().remove("credential_ref");
        object(&mut venue).unwrap().remove("credential_revision");
        let fixture = venue.set("fixture_credentials", Json::str("not-opened"));
        jsonutil::save(&path, &lane.set("venue", fixture)).unwrap();
        let legacy = ServiceConfig::load(&path).unwrap();
        assert_eq!(identity(&store, &legacy, false).unwrap().revision, Some(1));
        assert!(member(&store, &stale, "AUTHORIZE").is_err());
    }
}
