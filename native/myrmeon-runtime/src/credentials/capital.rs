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

mod extension;
#[cfg(feature = "capital-controlled-fixtures")]
mod renewal;

const REVIEW_SCHEMA: &str = "myrmeon-capital-operator-review/2";
const MAX_REVIEW_BYTES: u64 = 256 * 1024;
const MAX_MEMBERS: usize = 32;

struct Identity {
    owner: Digest,
    binding: Digest,
    venue_account: Digest,
    revision: Option<i64>,
}

// Controlled grants use the ordinary operator review catalogue. Only a native
// writer that confirmed its peer UID or wallet can establish the account owner.
// The lane digest covers the complete reviewed document, including its opening,
// loopback peer and credential reference. Never consult a LIVE slot here.
fn controlled_identity(store: &Store, lane: &ServiceConfig, revoke: bool) -> Result<Identity> {
    let prediction = lane.product == Product::PredictionClaim;
    let denied = || error(if prediction { "CONTROLLED_PREDICTION_CREDENTIAL_OWNER_MISMATCH" }
                          else { "CONTROLLED_SPOT_CREDENTIAL_OWNER_MISMATCH" });
    let digest = if prediction {
        lane.controlled_desk_digest()
    } else {
        lane.controlled_spot_digest
    }.ok_or_else(denied)?;
    let reference = lane.live_credential_ref().ok_or_else(denied)?;
    if lane.mode != Mode::LiveControlled
        || !prediction && (lane.product != Product::Spot || lane.venue_name != "binance" || lane.binance.is_none())
        || reference.id != lane.account
        || lane.live_config_digest.is_some()
        || !matches!(lane.opening_book, Some(OpeningBook::Static(_) | OpeningBook::DeskTickets))
    {
        return Err(denied());
    }
    let owner = Reference::live_owner(lane);
    let catalogue = store.read()?;
    let row = catalogue.rows()?.get(&reference.id).ok_or_else(denied)?;
    let binding = row.get("binding").ok_or_else(denied)?;
    let slot = slot_list(row)?.iter()
        .find(|slot| slot.int_field("revision") == Ok(reference.revision))
        .ok_or_else(denied)?;
    let scope = string(binding, "account_scope")?;
    if string(binding, "environment")? != super::CONTROLLED
        || string(binding, "venue")? != lane.venue_name
        || string(binding, "product")? != lane.product.as_str()
        || row.str_field("owner") != Ok(owner.hex().as_str())
        || slot.bool_field("used") != Ok(true)
        || !matches!(slot.int_field("last_verified_at_ns"), Ok(n) if n > 0)
        || (!revoke && (revision(row, "revision")? != reference.revision
            || string(row, "state")? != CONFIGURED))
    {
        return Err(denied());
    }
    Ok(Identity {
        owner,
        revision: Some(reference.revision),
        venue_account: Digest::of_json(&Json::array(vec![
            Json::str(&lane.venue_name), Json::str(lane.product.as_str()), Json::str(scope),
        ])),
        binding: if prediction {
            if !super::wallet_address(scope) || scope != scope.to_ascii_lowercase() {
                return Err(denied());
            }
            Digest::of_json(&Json::array(vec![
                Json::str("controlled-prediction-desk/1"), Json::str(&reference.id),
                Json::int(reference.revision), binding.clone(), Json::str(owner.hex()), Json::str(digest.hex()),
            ]))
        } else {
            let uid = scope.parse::<i64>().map_err(|_| denied())?;
            if uid <= 0 || uid.to_string() != scope { return Err(denied()); }
            myrmeon_core::core::IndependentSpotEvidence::controlled_account_binding(
                &lane.account, uid, reference.revision, digest,
            )
        },
    })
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
    if lane.mode == Mode::LiveControlled
        && (lane.controlled_spot_digest.is_some() || lane.controlled_prediction_digest.is_some()) {
        return controlled_identity(store, lane, revoke);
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

#[cfg(test)]
pub(super) fn check_controlled_review(store: &Store, expected: Digest) {
    let control = Json::parse(r#"{"control_addr":"127.0.0.1:1111","token":"fixture","control_token":"separate",
        "boot_file":"boot","mode":"LIVE_CONTROLLED","scope":"binance-BTCUSDT","timeline":"timeline"}"#).unwrap();
    let path = store.path.join("control.json");
    jsonutil::save(&path, &control).unwrap();
    let command = Json::parse(r#"{"command_id":"first","grant_id":"owner","grant_generation":1,"action":"AUTHORIZE",
        "principal_limit":"50","instruments":["BTCUSDT"],
        "task_limits":{"desktop":{"max_principal":"50","allow_additional_principal":false}}}"#).unwrap()
        .set("expires_at_ms", Json::int(i64::MAX));
    let entry = Json::parse(r#"{"account_id":"synthetic","credential_revision":1,"venue":"binance","product":"SPOT",
        "instrument":"BTCUSDT","asset":"USDT","principal":"private-operator"}"#).unwrap()
        .set("service_config", Json::str(store.path.join("fixture.json").to_str().unwrap()))
        .set("control_config", Json::str(path.to_str().unwrap()))
        .set("request", command);
    assert!(member(store, &entry.clone().set("principal", Json::str("other")), "AUTHORIZE").is_err());
    let entries = [member(store, &entry, "AUTHORIZE").unwrap()];
    let item = &entries[0];
    assert_eq!(item.identity.binding, expected);
    assert_eq!(item.request.str_field("credential_binding").unwrap(), expected.hex());
    let limits = Json::object().set("USDT", Json::str("50"));
    let (generation, envelope) = validate_batch(&entries, &limits, "owner").unwrap();
    assert!(!exact_review(&reviews(store).unwrap(), &item.identity, "first", &item.request));
    record_reviews(store, &entries, Some(("owner", generation, envelope)), &[], None).unwrap();
    let stored = reviews(store).unwrap();
    assert!(exact_review(&stored, &item.identity, "first", &item.request));
    let altered = item.request.clone().set("principal_limit", Json::str("51"));
    assert!(!exact_review(&stored, &item.identity, "first", &altered));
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
    if !matches!(action, "AUTHORIZE" | "REVOKE" | "EXIT_PRINCIPAL" | "EXIT_POSITION" | "EXTEND_GRANT")
        || action == "EXIT_POSITION" && (lane.mode != Mode::LiveControlled || lane.product != Product::Spot)
        || request.str_field("action") != Ok(action)
        || request.str_field("command_id") != Ok(command_id)
    {
        return Err(error("CAPITAL_OPERATOR_REVIEW_REQUIRED"));
    }
    if action == "EXTEND_GRANT" {
        extension::validate_command(lane, request)?;
    }
    let store = Store::local()?;
    let identity = identity(&store, lane, action == "REVOKE")?;
    if !exact_review(&reviews(&store)?, &identity, command_id, request) {
        #[cfg(feature = "capital-controlled-fixtures")]
        if action == "EXTEND_GRANT" && lane.mode == Mode::LiveControlled && command_id.starts_with("ar-") {
            return renewal::verify_pending(&store, lane, &identity, request);
        }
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
    member_and_lane(store, entry, expected).map(|(member, _)| member)
}

fn member_and_lane(store: &Store, entry: &Json, expected: &str) -> Result<(Member, ServiceConfig)> {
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
    if expected == "EXIT_POSITION"
        && (lane.mode != Mode::LiveControlled || lane.product != Product::Spot
            || std::env::var_os("MYRMEON_AGENT_CONTROL").is_some()
            || std::env::var_os("MYRMEON_MCP_CAPITAL_CAPABILITY_FILE").is_some())
    {
        return Err(error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED"));
    }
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
    // A controlled opening dispatches only for its private operator. Refuse a
    // different owner before recording an unusable grant generation.
    if (lane.controlled_spot_digest.is_some() || lane.controlled_prediction_digest.is_some())
        && (principal != "private-operator"
        || control_doc.get("principal").is_some() && control_doc.str_field("principal")? != principal)
    {
        return Err(error("PERSONAL_OWNER_REQUIRED"));
    }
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
    // Require the original private owner's evidence again under the review lock.
    // It is a comparison only. The native catalogue supplies the actual binding.
    let live_desk = lane.live_desk_owner();
    let switched = expected == "AUTHORIZE"
        && (authority_off(&request, "principal_limit") || authority_off(&request, "expires_at_ms"));
    let rule = expected.starts_with("RENEWAL_");
    if live_desk && reviewed.and_then(Json::as_str) != Some(identity.binding.hex().as_str())
        || !live_desk && reviewed.is_some()
        || (live_desk || switched || rule || expected == "EXTEND_GRANT") && (principal != "private-operator"
            || (live_desk || control_doc.get("principal").is_some()) && control_doc.str_field("principal")? != principal
            || std::env::var_os("MYRMEON_AGENT_CONTROL").is_some()
            || std::env::var_os("MYRMEON_MCP_CAPITAL_CAPABILITY_FILE").is_some()
            || std::env::var_os("MYRMEON_OPERATOR_ROOT").is_some())
    {
        return Err(error("DESK_CAPITAL_OPERATOR_REVIEW_REQUIRED"));
    }
    let member = Member {
        client,
        identity,
        account: lane.account.clone(),
        asset: lane.quote.clone(),
        timeline: lane.timeline.clone(),
        principal: principal.into(),
        request,
    };
    #[cfg(feature = "capital-controlled-fixtures")]
    if rule {
        renewal::check_lane(&lane)?;
        return Ok((member, lane));
    }
    if expected == "EXTEND_GRANT" {
        extension::validate_command(&lane, &member.request)?;
        return Ok((member, lane));
    }
    let command = CapitalCommand::from_json(&member.request)?;
    if matches!(command.action, CapitalAction::ExitPrincipal { .. } | CapitalAction::ExitPosition { .. })
        && (command.to_json() != member.request || principal != "private-operator"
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
        if (grant.desk_source.is_some() || grant.has_disabled_limit())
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
    Ok((member, lane))
}

// Core validates every member before batching. Only the exact OFF value
// may replace a finite amount or deadline in the private review catalogue.
fn authority_off(request: &Json, key: &str) -> bool {
    request.get(key) == Some(&Json::object().set("mode", Json::str("OFF")))
}

// Read only durable projections with no pending posting. A switched grant
// must agree with the owner's measured principal and display of headroom.
fn check_switched_projection(capital: &Json, grant: &CapitalGrant) -> Result<()> {
    if !grant.has_disabled_limit() { return Ok(()); }
    let allocated = Cash::parse(capital.str_field("allocated_principal")?)?;
    let consistent = match grant.principal_limit {
        None => authority_off(capital, "remaining_principal"),
        Some(limit) => allocated <= limit
            && Cash::parse(capital.str_field("remaining_principal")?)? == limit.checked_sub(allocated)?,
    };
    if allocated.is_negative() || !consistent
        || grant.expires_at_ms.is_none() && capital.bool_field("grant_expired")?
    {
        return Err(error("CAPITAL_REVIEW_GRANT_PROJECTION_MISMATCH"));
    }
    Ok(())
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
        let principal_off = authority_off(&entry.request, "principal_limit");
        let term_off = authority_off(&entry.request, "expires_at_ms");
        if principal_off || term_off {
            if entries.len() != 1 || entry.client.mode != Mode::LiveControlled
                || entry.request.get("principal_source").is_none()
                || entry.principal != "private-operator"
            {
                return Err(error("DESK_CAPITAL_SINGLE_ACCOUNT_REQUIRED"));
            }
            // No aggregate share can be inferred for OFF. Match the grant
            // and batch exactly and pin both choices across generations.
            if limits.len() != 1 || limits.get(&entry.asset) != entry.request.get("principal_limit") {
                return Err(error("CAPITAL_REVIEW_ASSET_LIMITS_MISMATCH"));
            }
            let envelope = Digest::of_json(&Json::array(vec![
                Json::str("desk"), Json::str(entry.identity.binding.hex()), Json::str(&entry.asset),
                Json::Bool(principal_off), Json::Bool(term_off),
            ]));
            return Ok((generation, envelope));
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
            if !authority_off(&entry.request, "expires_at_ms")
                && entry.request.int_field("expires_at_ms")? <= now_ms
            {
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
            if prior.expires_at_ms.is_none_or(|end| end <= expiry) { return Err(invalid()); }
            prior.grant.generation -= 1;
            prior.expires_at_ms = Some(expiry);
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
    let allocated = Cash::parse(capital.str_field("allocated_principal")?)?;
    if status.str_field("status")? != "OK" || capital.str_field("projection")? != "DURABLE"
        || capital.get("pending") != Some(&Json::Null)
        || current.bool_field("revoked")?
        || current.str_field("grant_id")? != next.grant_id
        || current.uint_field::<u64>("grant_generation")?.checked_add(1) != Some(next.generation)
        || current.str_field("credential_binding")? != next.credential_binding.hex()
        || current.str_field("principal")? != next.principal
        || next.desk_source.is_none() && current.get("principal_source") != entry.request.get("principal_source")
        || current.get("account_liability") != entry.request.get("account_liability")
        || allocated.is_negative() || next.principal_limit.is_some_and(|limit| allocated > limit)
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
        check_switched_projection(capital, &previous)?;
        if entry.client.mode == Mode::Live && status.str_field("desk_binding")? != entry.identity.binding.hex()
            || previous.to_json() != *current
            || !next.contains_time(u64::try_from(jsonutil::now_ns() / 1_000_000).map_err(|_| denied())?)
            || capital.bool_field("grant_expired")? && !matches!(
                (previous.expires_at_ms, next.expires_at_ms), (Some(old), Some(end)) if end > old
            )
        {
            return Err(denied());
        }
        if capital.bool_field("grant_expired")? {
            if task_addition_review(entry,status) {
                previous.validate_task_addition(&next)?;
            } else {
                previous.validate_expired_renewal(&next)?;
            }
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
    let mut query = Json::object().set("action", Json::str("STATUS"))
        .set("grant_id", Json::str(entry.request.str_field("grant_id")?))
        .set("grant_generation", Json::int(generation))
        .set("review_command_id", Json::str(id));
    if entry.request.str_field("action") == Ok("EXIT_POSITION") {
        query = query.set("inventory_instrument", Json::str(entry.request.str_field("instrument")?));
    }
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
fn inspect_exit(store: &Store, document: &Json, action: &str) -> Result<Vec<Json>> {
    let entry = member(store, document, action)?;
    let request = &entry.request;
    if exact_review(&reviews(store)?, &entry.identity, request.str_field("command_id")?, request) {
        return Ok(Vec::new());
    }
    let status = owner_status(&entry, request.int_field("grant_generation")?)?;
    let now = u64::try_from(jsonutil::now_ns() / 1_000_000)
        .map_err(|_| error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED"))?;
    validate_exit_review(&entry, &status, now)?;
    Ok(vec![proof(entry.identity.binding, request)])
}

fn validate_exit_review(entry: &Member, status: &Json, now: u64) -> Result<()> {
    let denied = || error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED");
    let action = CapitalCommand::from_json(&entry.request)?.action;
    let (grant, allocation_id, financial_revision, expires_at_ms) = match &action {
        CapitalAction::ExitPrincipal { grant, allocation_id, financial_revision, expires_at_ms, .. }
        | CapitalAction::ExitPosition { grant, allocation_id, financial_revision, expires_at_ms, .. } =>
            (grant, allocation_id, *financial_revision, *expires_at_ms),
        _ => return Err(denied()),
    };
    let capital = status.get("capital").ok_or_else(denied)?;
    let current = capital.get("grant").ok_or_else(denied)?;
    let balance = capital.get("source_balance").ok_or_else(denied)?;
    if authority_off(current, "principal_limit") || authority_off(current, "expires_at_ms") {
        let prior = CapitalGrant::read(current)?;
        check_switched_projection(capital, &prior)?;
        if entry.client.mode != Mode::LiveControlled { return Err(denied()); }
    }
    if status.str_field("status")? != "OK" || capital.str_field("projection")? != "DURABLE"
        || entry.client.mode == Mode::Live && status.str_field("desk_binding")? != entry.identity.binding.hex()
        || capital.get("pending") != Some(&Json::Null)
        || current.str_field("grant_id")? != grant.grant_id
        || current.uint_field::<u64>("grant_generation")? != grant.generation
        || current.str_field("principal")? != entry.principal
        || current.str_field("credential_binding")? != entry.identity.binding.hex()
        || current.get("principal_source").and_then(Json::as_object).is_none()
        || (!current.bool_field("revoked")? && (authority_off(current, "expires_at_ms")
            || !capital.bool_field("grant_expired")? && current.uint_field::<u64>("expires_at_ms")? > now))
        || balance.bool_field("funding_evidence_ready")? || !balance.bool_field("exit_evidence_ready")?
        || balance.uint_field::<u64>("financial_revision")? != financial_revision
        || expires_at_ms <= now
        || expires_at_ms - now > CapitalCommand::MAX_EXIT_REVIEW_MS
    {
        return Err(denied());
    }
    let book = capital.get("allocations").and_then(Json::as_array).ok_or_else(denied)?
        .iter().find(|b| b.str_field("allocation_id") == Ok(allocation_id.as_str())).ok_or_else(denied)?;
    match action {
        CapitalAction::ExitPrincipal { amount, other_cash, .. } =>
            validate_exit_book(book, financial_revision, amount, other_cash),
        CapitalAction::ExitPosition { instrument, asset, quantity, .. } => {
            // The current desk and source book must be distinct. The private
            // inventory answer and grant came from the same owner STATUS.
            let inventory = status.get("inventory").ok_or_else(denied)?;
            let strategy = book.str_field("strategy_id")?;
            let free = inventory.get("free_by_strategy").ok_or_else(denied)?;
            if entry.client.mode != Mode::LiveControlled || !current.bool_field("revoked")?
                || strategy == "desk-tickets" || book.get("financial_view_unavailable_reason").is_some()
                || book.uint_field::<u64>("financial_revision")? != financial_revision
                || inventory.uint_field::<u64>("financial_revision")? != financial_revision
                || inventory.str_field("instrument")? != instrument.as_str()
                || inventory.str_field("asset")? != asset.as_str() || asset.as_str() == entry.asset
                || !quantity.is_positive() || Cash::parse(free.str_field(strategy)?)? < quantity
                || !Cash::parse(book.get("revolving").ok_or_else(denied)?.str_field("deficit")?)?.is_zero()
            {
                return Err(denied());
            }
            Ok(())
        }
        _ => Err(denied()),
    }
}

// A withdrawal is independent of the expired strategy's trading limit.
// Bind both amounts to the same durable, flat projection checked by Core.
fn validate_exit_book(book: &Json, financial_revision: u64, amount: Cash, other_cash: Cash) -> Result<()> {
    let denied = || error("DESK_CAPITAL_EXIT_REVIEW_REQUIRED");
    let managed = Cash::parse(book.str_field("managed_principal")?)?;
    let surplus = Cash::parse(book.str_field("surplus")?)?;
    let free = Cash::parse(book.str_field("free_cash")?)?;
    let (principal, other) = if book.get("refundable_principal").is_some()
        || book.get("refundable_other_cash").is_some()
    {
        let p = Cash::parse(book.str_field("refundable_principal")?)?;
        let o = Cash::parse(book.str_field("refundable_other_cash")?)?;
        if book.str_field("net_realized_profit").is_err() || p.is_negative() || p > managed
            || o != surplus.max(free.checked_sub(managed)?).min(free)
        {
            return Err(denied());
        }
        (p, o)
    } else {
        (managed, surplus)
    };
    if book.uint_field::<u64>("financial_revision")? != financial_revision
        || book.get("financial_view_unavailable_reason").is_some()
        || amount.is_negative() || amount > principal || other_cash.is_negative() || surplus.is_negative()
        || amount.is_zero() && other_cash.is_zero()
        || other_cash > other || amount.is_positive() && other_cash != other
        || free != principal.checked_add(other)?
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
// Avoid reserving a generation for a review that the current owner already
// knows is stale. A preflight never replaces the atomic check at posting.
fn verify_takeover_precondition(entry: &Member, status: &Json) -> Result<()> {
    if let Some(reviewed) = entry.request.get("reviewed_replacement_digest") {
        if status.get("reviewed_replacement_digest") != Some(reviewed) && !task_addition_review(entry,status) {
            return Err(error("CAPITAL_REPLACEMENT_REVIEW_STALE"));
        }
    }
    Ok(())
}

// An ordinary prior-state review cannot approve a larger Task set. Recompute
// the exact two-sided review from this owner's status and the parsed command.
fn task_addition_review(entry: &Member, status: &Json) -> bool {
    let Some(capital) = status.get("capital") else {return false;};
    if entry.client.mode != Mode::LiveControlled || capital.bool_field("grant_expired") != Ok(true) {
        return false;
    }
    let Ok(prior) = status.str_field("reviewed_replacement_digest").and_then(Digest::parse_hex) else {return false;};
    let Ok(command) = CapitalCommand::from_json(&entry.request) else {return false;};
    let CapitalAction::Authorize(next) = command.action else {return false;};
    command.reviewed_replacement_digest == Some(next.task_addition_digest(prior))
        && capital.get("grant").and_then(|g| CapitalGrant::read(g).ok())
            .is_some_and(|current| current.validate_task_addition(&next).is_ok())
}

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
        verify_takeover_precondition(&entry, &status)?;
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
    if entries.iter().any(|entry| entry.request.str_field("action") == Ok("EXTEND_GRANT"))
        && (entries.len() != 1 || batch.is_some() || replacement.is_some())
    {
        return Err(error("CAPITAL_SINGLE_EXTENSION_REQUIRED"));
    }
    if batch.is_some_and(|(_, generation, _)| generation > 1)
        || entries.iter().any(|entry| matches!(entry.request.str_field("action"), Ok("EXIT_PRINCIPAL" | "EXIT_POSITION" | "EXTEND_GRANT"))
            || entry.client.mode == Mode::Live && entry.request.get("principal_source").is_some())
    {
        for entry in entries {
            if !checked.contains(&proof(entry.identity.binding, &entry.request))
                && !exact_review(&reviewed, &entry.identity, entry.request.str_field("command_id")?, &entry.request)
            {
                return Err(error(if matches!(entry.request.str_field("action"), Ok("EXIT_PRINCIPAL" | "EXIT_POSITION")) {
                    "DESK_CAPITAL_EXIT_REVIEW_REQUIRED"
                } else if entry.request.str_field("action") == Ok("EXTEND_GRANT") {
                    "DESK_CAPITAL_EXTENSION_REVIEW_REQUIRED"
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

/// Review exact grants, extensions, revocations or one-time exits in the private local operator CLI.
/// Review storage is atomic across a batch. Dispatch receipts come from each owner.
pub fn capital_operator_command(action: &str, stdin: impl Read) -> Result<Json> {
    let single = match action {
        "extend" => Some("EXTEND_GRANT"),
        "exit-principal" => Some("EXIT_PRINCIPAL"),
        "exit-position" => Some("EXIT_POSITION"),
        "revoke" => Some("REVOKE"),
        "grant" | "delegate" => None,
        #[cfg(feature = "capital-controlled-fixtures")]
        "renewal" => None,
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
    #[cfg(feature = "capital-controlled-fixtures")]
    if action == "renewal" {
        return renewal::command(&document.0);
    }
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
            Some("EXTEND_GRANT") => (extension::inspect(&store, &document.0)?, None),
            Some(exit @ ("EXIT_PRINCIPAL" | "EXIT_POSITION")) => (inspect_exit(&store, &document.0, exit)?, None),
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
    fn exit_position_reviews_only_revoked_current_source_inventory() {
        let mut entry = sample_member("local", "USDT", "50");
        entry.client.mode = Mode::LiveControlled;
        entry.principal = "private-operator".into();
        entry.request = Json::parse(r#"{"command_id":"return-1","action":"EXIT_POSITION","grant_id":"owner",
            "grant_generation":1,"allocation_id":"A","instrument":"BTCUSDT","asset":"BTC","quantity":"0.25",
            "financial_revision":9,"expires_at_ms":1500}"#).unwrap();
        let grant = Json::parse(r#"{"grant_id":"owner","grant_generation":1,"principal":"private-operator",
            "revoked":true,"principal_source":{"book":"desk-tickets"}}"#).unwrap()
            .set("credential_binding", Json::str(entry.identity.binding.hex()));
        let capital = Json::parse(r#"{"projection":"DURABLE","pending":null,"grant_expired":true,
            "source_balance":{"book":"desk-tickets","asset":"USDT","funding_evidence_ready":false,
                "exit_evidence_ready":true,"financial_revision":9},
            "allocations":[{"allocation_id":"A","strategy_id":"first","financial_revision":9,
                "deployed_capital":"25","revolving":{"deficit":"0"}}]}"#).unwrap()
            .set("grant", grant.clone());
        let inventory = Json::parse(r#"{"instrument":"BTCUSDT","asset":"BTC","financial_revision":9,
            "free_by_strategy":{"desk-tickets":"0","first":"0.25","sibling":"2"}}"#).unwrap();
        let status = Json::object().set("status", Json::str("OK"))
            .set("capital", capital.clone()).set("inventory", inventory.clone());
        validate_exit_review(&entry, &status, 1000).unwrap();
        let expired = capital.set("grant", grant.set("revoked", Json::Bool(false)).set("expires_at_ms", Json::int(500)));
        assert!(validate_exit_review(&entry, &status.clone().set("capital", expired), 1000).is_err());
        let stale = inventory.clone().set("financial_revision", Json::int(8));
        assert!(validate_exit_review(&entry, &status.clone().set("inventory", stale), 1000).is_err());
        let reserved = inventory.set("free_by_strategy", Json::parse(r#"{"first":"0.24","sibling":"2"}"#).unwrap());
        assert!(validate_exit_review(&entry, &status.set("inventory", reserved), 1000).is_err());
    }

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
        let outbound = book.clone().set("managed_principal", Json::str("400"))
            .set("surplus", Json::str("0")).set("free_cash", Json::str("299.99"))
            .set("refundable_principal", Json::str("299.99")).set("refundable_other_cash", Json::str("0"))
            .set("net_realized_profit", Json::str("0"));
        check(&outbound, "1", "0").unwrap();
        assert!(check(&outbound, "300", "0").is_err());
        assert!(check(&outbound.clone().set("net_realized_profit", Json::Null), "1", "0").is_err());
        let receipt = outbound.set("managed_principal", Json::str("0"))
            .set("refundable_principal", Json::str("0")).set("refundable_other_cash", Json::str("299.99"));
        check(&receipt, "0", "299.99").unwrap();
        assert!(check(&receipt, "1", "298.99").is_err());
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
            entry.clone().set("request", grant.clone().set("principal_limit", Json::object().set("mode", Json::str("OFF")))),
            entry.clone().set("request", grant.clone().set("expires_at_ms", Json::object().set("mode", Json::str("OFF")))),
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

    pub(super) fn fixture(label: &str) -> (Store, Json, Json) {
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
    fn g6_switch_review_requires_one_exact_private_desk_and_immutable_modes() {
        let off = Json::object().set("mode", Json::str("OFF"));
        for (principal_off, term_off) in [(true, false), (false, true), (true, true)] {
            let (store, _, entry) = fixture("grant-switch");
            let original = entry.get("request").unwrap();
            let mut request = original.clone();
            if principal_off { request = request.set("principal_limit", off.clone()); }
            if term_off { request = request.set("expires_at_ms", off.clone()); }
            let prepare = |row| member(&store, &entry.clone().set("request", row), "AUTHORIZE");
            let limits = Json::object().set("USDT", request.get("principal_limit").unwrap().clone());
            let different = if principal_off { Json::str("50") } else { off.clone() };
            let item = prepare(request.clone()).unwrap();
            let CapitalAction::Authorize(grant) = CapitalCommand::from_json(&item.request).unwrap().action
                else { panic!("expected desk grant") };
            let entries = [item];
            assert!(validate_batch(&entries, &Json::object().set("USDT", different), "owner").is_err());
            assert!(validate_batch(&[prepare(request.clone()).unwrap(), prepare(request.clone()).unwrap()],
                &limits, "owner").is_err());
            let (generation, envelope) = validate_batch(&entries, &limits, "owner").unwrap();
            let batch = Some(("owner", generation, envelope));
            record_reviews(&store, &entries, batch, &[], None).unwrap();
            record_reviews(&store, &entries, batch, &[], None).unwrap();
            let document = reviews(&store).unwrap();
            assert!(exact_review(&document, &entries[0].identity, "first", &entries[0].request));
            let capital = Json::parse(r#"{"projection":"DURABLE","pending":null,"grant_expired":false,
                "allocated_principal":"40","task_committed":{"desktop":"40"}}"#).unwrap()
                .set("grant", grant.to_json())
                .set("remaining_principal", if principal_off { off.clone() } else { Json::str("10") });
            let status = Json::object().set("status", Json::str("OK")).set("capital", capital.clone());
            let next = request.clone().set("command_id", Json::str("second")).set("grant_generation", Json::int(2));
            let reviewed = prepare(next.clone()).unwrap();
            validate_renewal(&reviewed, &status).unwrap();
            for bad in [Json::Null, Json::str("0"), Json::object().set("mode", Json::str("UNKNOWN"))] {
                let stale = status.clone().set("capital", capital.clone().set("remaining_principal", bad));
                assert!(validate_renewal(&reviewed, &stale).is_err());
            }
            for key in ["principal_limit", "expires_at_ms"] {
                let flipped = if request.get(key) == Some(&off) { original.get(key).unwrap() } else { &off };
                let changed = prepare(next.clone().set(key, flipped.clone())).unwrap();
                assert!(validate_renewal(&changed, &status).is_err());
                let limits = Json::object().set("USDT", changed.request.get("principal_limit").unwrap().clone());
                let checked = [proof(changed.identity.binding, &changed.request)];
                let changed = [changed];
                let (generation, envelope) = validate_batch(&changed, &limits, "owner").unwrap();
                assert!(record_reviews(&store, &changed, Some(("owner", generation, envelope)), &checked, None).is_err());
                assert_eq!(reviews(&store).unwrap(), document);
            }
        }
    }

    #[test]
    fn g6_invalid_switches_never_reserve_a_generation() {
        let (store, _, entry) = fixture("grant-switch-invalid");
        let off = Json::object().set("mode", Json::str("OFF"));
        let request = entry.get("request").unwrap().clone()
            .set("principal_limit", off.clone()).set("expires_at_ms", off.clone());
        let prepare = |row| member(&store, &entry.clone().set("request", row), "AUTHORIZE");
        for key in ["principal_limit", "expires_at_ms"] {
            let mut missing = request.clone();
            object(&mut missing).unwrap().remove(key);
            assert!(prepare(missing).is_err());
            for invalid in [Json::Null, Json::int(0), Json::str("OFF"), Json::Bool(false),
                Json::object().set("mode", Json::str("UNKNOWN")), off.clone().set("value", Json::int(1))]
            {
                assert!(prepare(request.clone().set(key, invalid)).is_err());
            }
        }
        for key in ["principal_source", "task_limits"] {
            let mut missing = request.clone();
            object(&mut missing).unwrap().remove(key);
            assert!(prepare(missing).is_err());
        }
        assert!(prepare(request.clone().set("account_liability", Json::str("FULL_USD_M_WALLET"))).is_err());
        assert!(member(&store, &entry.clone().set("request", request.clone())
            .set("principal", Json::str("delegate")), "AUTHORIZE").is_err());
        let over = Json::parse(r#"{"desktop":{"max_principal":"51","allow_additional_principal":false}}"#).unwrap();
        assert!(prepare(request.set("task_limits", over)).is_err());
        assert!(!store.path.join("capital-reviews.sec").exists());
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
        let placeholder = Cash::from_raw(10_i128.pow(26) - 1);
        grant.principal_limit = Some(placeholder);
        assert!(grant.validate_new_principal_limits(placeholder).is_err());
        let finite = Cash::from_raw(placeholder.raw() - 1);
        grant.principal_limit = Some(finite);
        assert!(grant.validate_new_principal_limits(finite).is_ok());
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
        let digest = Json::str(Digest::of(b"reviewed-contract-set").hex());
        let guarded = prepare(next.clone().set("reviewed_replacement_digest", digest.clone())).unwrap();
        for status in [current.clone(), current.clone().set("reviewed_replacement_digest",
            Json::str(Digest::of(b"changed-contract-set").hex()))] {
            let err = verify_takeover_precondition(&guarded, &status).unwrap_err();
            assert!(err.to_string().contains("CAPITAL_REPLACEMENT_REVIEW_STALE"));
        }
        let matching = current.clone().set("reviewed_replacement_digest", digest);
        verify_takeover_precondition(&guarded, &matching).unwrap();
        validate_renewal(&guarded, &matching).unwrap();
        verify_takeover_precondition(&prepare(next.clone()).unwrap(), &current).unwrap();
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

    // Real review storage and Core posting. STATUS and journal ACKs are supplied
    // in process. No Service, control IPC, bridge result files or venue are used.
    mod guarded_catalogue {
        use super::*;
        use myrmeon_core::capital::CapitalSubmission;
        use myrmeon_core::core::EconomicCore;
        use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};

        const REVIEW: &str = "reviewed_replacement_digest";

        fn now() -> i64 {
            jsonutil::now_ns() / 1_000_000
        }

        fn status(core: &EconomicCore) -> Json {
            Json::object().set("status", Json::str("OK"))
                .set("capital", core.capital().to_json().set("projection", Json::str("DURABLE")))
                .set(REVIEW, Json::str(core.reviewed_replacement_digest().unwrap().hex()))
        }

        fn record(store: &Store, item: &Member, checked: &[Json], old: Option<&Replacement>) -> Result<()> {
            let _edit = store.edit_lock()?;
            let entries = std::slice::from_ref(item);
            let limits = Json::object().set("USDT", Json::str("50"));
            let (generation, envelope) = validate_batch(entries, &limits, "owner")?;
            record_reviews(store, entries, Some(("owner", generation, envelope)), checked, old)
        }

        fn checked(item: &Member, owner: &Json) -> Result<[Json; 1]> {
            verify_takeover_precondition(item, owner)?;
            validate_renewal(item, owner)?;
            Ok([proof(item.identity.binding, &item.request)])
        }

        struct Case {
            store: Store,
            lane: Json,
            core: EconomicCore,
            logical: LogicalTime,
            mono: MonoTime,
            first_deadline: i64,
            until: i64,
        }

        impl Case {
            fn new(label: &str, term: i64) -> Self {
                let (store, _, entry) = fixture(label);
                let config = ServiceConfig::load(&store.path.join("lane.json")).unwrap();
                let timeline = TimelineId::new(&config.timeline).unwrap();
                let mut core = crate::service::configured_core(&config, &timeline).unwrap();
                crate::service::install_opening_state(&config, &mut core).unwrap();
                let logical = LogicalTime::new(timeline, 1);
                let mono = MonoTime::new("catalogue", 1);
                let start = now();
                let until = start + term;
                let first_deadline = until - 100;
                let first = entry.get("request").unwrap().clone()
                    .set("expires_at_ms", Json::int(first_deadline));
                let initial = member(&store, &entry.clone().set("request", first.clone()), "AUTHORIZE").unwrap();
                record(&store, &initial, &[], None).unwrap();
                let command = CapitalCommand::from_json(&initial.request).unwrap();
                let CapitalSubmission::Pending(receipt) = core.propose_capital_command(
                    &command, start as u64, &logical, &mono).unwrap() else { panic!("expected first grant") };
                core.ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id).unwrap().unwrap();
                let guarded = first.set("grant_generation", Json::int(2)).set("command_id", Json::str("guarded"))
                    .set("expires_at_ms", Json::int(until)).set(REVIEW, status(&core).get(REVIEW).unwrap().clone());
                Self { store, lane: entry.set("request", guarded), core, logical, mono, first_deadline, until }
            }

            fn item(&self) -> Member {
                member(&self.store, &self.lane, "AUTHORIZE").unwrap()
            }

            fn reserve(&self) -> CapitalCommand {
                let item = self.item();
                let command = CapitalCommand::from_json(&item.request).unwrap();
                self.core.preflight_capital_command(&command, (self.first_deadline - 1) as u64).unwrap();
                record(&self.store, &item, &checked(&item, &status(&self.core)).unwrap(), None).unwrap();
                command
            }

            fn previous(&self) -> Json {
                Json::object().set("command_id", Json::str("guarded")).set("expires_at_ms", Json::int(self.until))
                    .set("request", self.lane.get("request").unwrap().clone())
            }

            fn fresh(&self) -> Member {
                let request = self.lane.get("request").unwrap().clone()
                    .set("command_id", Json::str("fresh")).set("expires_at_ms", Json::int(i64::MAX))
                    .set(REVIEW, status(&self.core).get(REVIEW).unwrap().clone());
                member(&self.store, &self.lane.clone().set("request", request), "AUTHORIZE").unwrap()
            }
        }

        #[test]
        fn g6_unposted_open_term_review_cannot_install_authority_on_recovery() {
            use crate::recovery::{DurableEpoch, replay_durable_epochs};
            let (store, _, entry) = fixture("unposted-off");
            let request = entry.get("request").unwrap().clone()
                .set("expires_at_ms", Json::object().set("mode", Json::str("OFF")));
            let item = member(&store, &entry.set("request", request), "AUTHORIZE").unwrap();
            record(&store, &item, &[], None).unwrap();
            let document = reviews(&store).unwrap();
            assert!(exact_review(&document, &item.identity, "first", &item.request));

            // Simulate a cut after the catalogue write, before owner IPC.
            let config = ServiceConfig::load(&store.path.join("lane.json")).unwrap();
            let timeline = TimelineId::new(&config.timeline).unwrap();
            let mut recovered = crate::service::configured_core(&config, &timeline).unwrap();
            crate::service::install_opening_state(&config, &mut recovered).unwrap();
            let empty = replay_durable_epochs(&[], &mut recovered).unwrap();
            assert_eq!(empty.events, 0);
            assert!(recovered.capital().grant().is_none());
            assert!(recovered.capital().receipt("first").is_none());

            // Positive control. The same command must actually reach the
            // writer and enter the durable prefix before replay installs it.
            let command = CapitalCommand::from_json(&item.request).unwrap();
            let mut writer = recovered.clone();
            let logical = LogicalTime::new(timeline, 1);
            let mono = MonoTime::new("catalogue", 1);
            let CapitalSubmission::Pending(receipt) = writer.propose_capital_command(
                &command, now() as u64, &logical, &mono).unwrap() else { panic!("expected pending grant") };
            let epoch = DurableEpoch {
                epoch: receipt.epoch,
                durable_prefix: receipt.sequence,
                durable_digest: receipt.event_id,
                events: writer.drain_events(),
            };
            assert_eq!(replay_durable_epochs(&[epoch], &mut recovered).unwrap().events, 1);
            assert_eq!(recovered.capital().confirmed_grant().unwrap().expires_at_ms, None);
            assert!(recovered.capital().receipt("first").is_some());
            assert_eq!(reviews(&store).unwrap(), document);
        }

        #[test]
        fn g3_expired_desk_requires_one_exact_task_review_before_reservation() {
            let mut case = Case::new("task-addition", 60_000);
            let mut next = case.lane.get("request").unwrap().clone();
            let tasks = next.get("task_limits").unwrap().clone()
                .set("second",Json::object().set("max_principal",Json::str("10"))
                    .set("allow_additional_principal",Json::Bool(false)));
            let source = next.get("principal_source").unwrap().clone();
            let owners = source.get("strategies_by_task").unwrap().clone()
                .set("second",Json::array(vec![Json::str("B")]));
            next = next.set("task_limits",tasks.clone())
                .set("principal_source",source.set("strategies_by_task",owners));
            let member_for = |row| member(&case.store,&case.lane.clone().set("request",row),"AUTHORIZE").unwrap();
            let member = member_for(next.clone());
            let CapitalAction::Authorize(proposal) = CapitalCommand::from_json(&member.request).unwrap().action
                else {unreachable!()};
            let stale = proposal.task_addition_digest(case.core.reviewed_replacement_digest().unwrap());
            assert!(checked(&member_for(next.clone().set(REVIEW,Json::str(stale.hex()))),&status(&case.core)).is_err());
            let at = case.first_deadline as u64;
            assert!(case.core.observe_grant_expiry(at,&case.logical,&case.mono).unwrap());
            let owner = status(&case.core);
            let prior = case.core.reviewed_replacement_digest().unwrap();
            for wrong in [stale, prior] {
                assert!(checked(&member_for(next.clone().set(REVIEW,Json::str(wrong.hex()))),&owner).is_err());
            }
            let digest = case.core.reviewed_task_addition_digest(&proposal).unwrap();
            let reviewed = next.set(REVIEW,Json::str(digest.hex()));
            let changed = tasks.get("second").unwrap().clone().set("max_principal",Json::str("9"));
            assert!(checked(&member_for(reviewed.clone().set("task_limits",tasks.set("second",changed))),&owner).is_err());
            let item = member_for(reviewed);
            let evidence = checked(&item,&owner).unwrap();
            record(&case.store,&item,&evidence,None).unwrap();
            let command = CapitalCommand::from_json(&item.request).unwrap();
            let CapitalSubmission::Pending(receipt) = case.core.propose_capital_command(
                &command,at+1,&case.logical,&case.mono).unwrap() else {panic!("expected new Task review")};
            case.core.ack_capital_command(receipt.epoch,receipt.sequence,receipt.event_id).unwrap().unwrap();
            assert_eq!(case.core.capital().confirmed_grant(),Some(&proposal));
            assert!(case.core.capital().allocations().next().is_none());
        }

        #[test]
        fn missing_or_stale_owner_digest_leaves_generation_available() {
            let case = Case::new("early", 60_000);
            let item = case.item();
            let original = reviews(&case.store).unwrap();
            let mut absent = status(&case.core);
            object(&mut absent).unwrap().remove(REVIEW);
            for owner in [absent.clone(), absent.set(REVIEW, Json::str(Digest::of(b"changed").hex()))] {
                assert!(checked(&item, &owner).unwrap_err().to_string().contains("CAPITAL_REPLACEMENT_REVIEW_STALE"));
                assert!(record(&case.store, &item, &[], None).is_err());
                assert_eq!(reviews(&case.store).unwrap(), original);
            }
            case.reserve();
            assert!(exact_review(&reviews(&case.store).unwrap(), &item.identity, "guarded", &item.request));
        }

        #[test]
        fn late_core_refusal_preserves_reservation_until_exact_expired_replacement() {
            let mut case = Case::new("late", 2_000);
            let command = case.reserve();
            let reserved = reviews(&case.store).unwrap();
            assert!(case.core.observe_grant_expiry(case.first_deadline as u64, &case.logical, &case.mono).unwrap());
            let before = case.core.financial_revision();
            let error = case.core.propose_capital_command(&command, case.first_deadline as u64,
                &case.logical, &case.mono).unwrap_err();
            assert!(error.to_string().contains("desk replacement review is stale"));
            assert_eq!(case.core.financial_revision(), before);
            assert!(case.core.capital_command_receipt(&command).unwrap().is_none());
            let old = case.item();
            assert!(exact_review(&reserved, &old.identity, "guarded", &old.request));
            assert_eq!(reviews(&case.store).unwrap(), reserved);
            let fresh = case.fresh();
            let owner = status(&case.core);
            assert_ne!(old.request.get(REVIEW), fresh.request.get(REVIEW));
            let proofs = checked(&fresh, &owner).unwrap();
            let previous = case.previous();
            assert!(check_replacement(&fresh, &previous, &owner, case.until - 1).is_err());
            let conflict = record(&case.store, &fresh, &proofs, None).unwrap_err();
            assert!(conflict.to_string().contains("CAPITAL_OPERATOR_REVIEW_ID_CONFLICT"));
            assert_eq!(reviews(&case.store).unwrap(), reserved);

            // record_batch and retire_expired read wall time. Cross the deadline
            // of the actual stored command, without changing its proof on disk.
            let remaining = case.until - now();
            if remaining > 0 {
                assert!(remaining <= 2_000);
                jsonutil::sleep_ms(remaining as u64 + 10);
            }
            assert!(now() >= case.until);
            record(&case.store, &old, &[], None).unwrap();
            assert!(record(&case.store, &fresh, &proofs, None).is_err());
            // Without the original request the native shorthand substitutes
            // the fresh digest. This cannot prove the old catalogue entry.
            let mut short = previous.clone();
            object(&mut short).unwrap().remove("request");
            let wrong = check_replacement(&fresh, &short, &owner, case.until).unwrap();
            assert!(record(&case.store, &fresh, &proofs, Some(&wrong)).is_err());
            assert_eq!(reviews(&case.store).unwrap(), reserved);
            // The bridge separately requires a saved rejection. The native
            // operator receives only the exact old request and a current STATUS.
            let replacement = check_replacement(&fresh, &previous, &owner, case.until).unwrap();
            record(&case.store, &fresh, &proofs, Some(&replacement)).unwrap();
            let retired = reviews(&case.store).unwrap();
            let key = review_key(old.identity.owner, "guarded");
            assert_eq!(retired.get("commands").unwrap().get(&key), Some(&proof(old.identity.binding, &old.request)));
            assert_eq!(retired.get("retired").unwrap().get(&key), Some(&proofs[0]));
            assert!(!exact_review(&retired, &old.identity, "guarded", &old.request));
            assert!(exact_review(&retired, &fresh.identity, "fresh", &fresh.request));
            assert!(record(&case.store, &old, &[], None).is_err());
            assert_eq!(reviews(&case.store).unwrap(), retired);
        }

        #[test]
        fn lost_success_reply_keeps_original_receipt_and_blocks_same_generation_replacement() {
            let mut case = Case::new("lost", 60_000);
            let command = case.reserve();
            let reserved = reviews(&case.store).unwrap();
            let sent = (case.first_deadline - 1) as u64;
            let CapitalSubmission::Pending(receipt) = case.core.propose_capital_command(
                &command, sent, &case.logical, &case.mono).unwrap() else { panic!("expected replacement") };
            assert_eq!(case.core.capital_command_receipt(&command).unwrap(),
                Some(CapitalSubmission::Pending(receipt.clone())));
            assert_eq!(reviews(&case.store).unwrap(), reserved);
            case.core.ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id).unwrap().unwrap();
            // Simulate no reply reaching the caller. Only original-ID lookup
            // recovers the receipt. Catalogue contents alone cannot prove success.
            let revision = case.core.financial_revision();
            let old = case.item();
            record(&case.store, &old, &[], None).unwrap();
            let retry = case.core.propose_capital_command(&command, case.until as u64,
                &case.logical, &case.mono).unwrap();
            assert_eq!(retry, CapitalSubmission::Durable(receipt));
            assert_eq!(case.core.financial_revision(), revision);
            let fresh = case.fresh();
            let owner = status(&case.core);
            verify_takeover_precondition(&fresh, &owner).unwrap();
            assert!(check_replacement(&fresh, &case.previous(), &owner, case.until).is_err());
            assert_eq!(reviews(&case.store).unwrap(), reserved);
        }
    }
}
