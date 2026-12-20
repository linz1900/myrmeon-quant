//! Private operator review of exact capital commands. The account Service owns the
//! grant, balances, remaining authority and submission receipts in its Journal.
use super::{
    CONFIGURED, Reference, Store, error, fields, object, parse, revision, slot_list, storage,
    string,
};
use crate::control_client::{self, ControlClientConfig};
use crate::jsonutil;
use crate::service::ServiceConfig;
use myrmeon_core::capital::{CapitalAccountLiability, CapitalAction, CapitalCommand};
use myrmeon_core::error::Result;
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{Digest, Mode, Product};
use myrmeon_core::json::Json;
use myrmeon_platform::clock::boot_namespace;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;
use zeroize::Zeroizing;

const REVIEW_SCHEMA: &str = "myrmeon-capital-operator-review/1";
const MAX_REVIEW_BYTES: u64 = 256 * 1024;
const MAX_MEMBERS: usize = 32;

struct Identity {
    owner: Digest,
    binding: Digest,
    venue_account: Digest,
    revision: i64,
}

fn identity(store: &Store, lane: &ServiceConfig, revoke: bool) -> Result<Identity> {
    if lane.opening_book.is_none() {
        return Err(error("CAPITAL_ACCOUNT_OWNER_REQUIRED"));
    }
    #[cfg(feature = "capital-controlled-fixtures")]
    if lane.mode == Mode::LiveControlled {
        let (binding, _) = lane.capital_fixture.as_ref().ok_or_else(|| error("CAPITAL_CONTROLLED_AUTHORITY_REQUIRED"))?;
        return Ok(Identity { owner: Reference::live_owner(lane), binding: *binding, revision: 1,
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
        revision: reference.revision,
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
    let path = store.path.join("capital-reviews.sec");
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
    if value.str_field("schema") != Ok(REVIEW_SCHEMA) {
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

pub(crate) fn verify_capital_operator(
    lane: &ServiceConfig,
    action: &str,
    command_id: &str,
    request: &Json,
) -> Result<Digest> {
    if !matches!(action, "AUTHORIZE" | "REVOKE")
        || request.str_field("action") != Ok(action)
        || request.str_field("command_id") != Ok(command_id)
    {
        return Err(error("CAPITAL_OPERATOR_REVIEW_REQUIRED"));
    }
    let store = Store::local()?;
    let identity = identity(&store, lane, action == "REVOKE")?;
    let key = review_key(identity.owner, command_id);
    if reviews(&store)?
        .get("commands")
        .and_then(|commands| commands.get(&key))
        != Some(&proof(identity.binding, request))
    {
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

fn member(store: &Store, entry: &Json, revoke: bool) -> Result<Member> {
    fields(
        entry,
        &[
            "service_config",
            "control_config",
            "account_id",
            "credential_revision",
            "venue",
            "product",
            "instrument",
            "asset",
            "principal",
            "request",
        ],
    )?;
    let service = Path::new(string(entry, "service_config")?);
    let control = Path::new(string(entry, "control_config")?);
    if !service.is_absolute() || !control.is_absolute() {
        return Err(error("CAPITAL_ABSOLUTE_CONFIG_PATHS_REQUIRED"));
    }
    let lane = ServiceConfig::load(service)?;
    let client = ControlClientConfig::load(control)?;
    let control_doc = jsonutil::load(control)?;
    let identity = identity(store, &lane, revoke)?;
    if string(entry, "account_id")? != lane.account
        || revision(entry, "credential_revision")? != identity.revision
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
    if request.str_field("action")? != if revoke { "REVOKE" } else { "AUTHORIZE" } {
        return Err(error("CAPITAL_REVIEW_ACTION_MISMATCH"));
    }
    if !revoke {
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
        if instruments.iter().any(|row| row.as_str().is_none_or(|instrument|
            instrument != lane.instrument && !lane.spot_instruments.contains_key(instrument)))
        {
            return Err(error("CAPITAL_REVIEW_INSTRUMENT_OUTSIDE_LANE"));
        }
        let cap = Cash::parse(request.str_field("principal_limit")?)?;
        if cap.raw() <= 0 || cap > lane.capital.cap {
            return Err(error("CAPITAL_REVIEW_LIMIT_EXCEEDS_LANE_CAP"));
        }
    }
    let command = CapitalCommand::from_json(&request)?;
    if let CapitalAction::Authorize(grant) = &command.action {
        if grant.desk_source.is_some() && !lane.accepts_desk_grant(grant) {
            return Err(error("DESK_CAPITAL_NOT_ENABLED"));
        }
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
    let envelope = Digest::of_json(&Json::array(vec![canonical_limits, Json::array(shares)]));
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

fn record_reviews(
    store: &Store,
    entries: &[Member],
    batch: Option<(&str, i64, Digest)>,
) -> Result<()> {
    let mut reviewed = reviews(store)?;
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
        &store.path.join("capital-reviews.sec"),
        Zeroizing::new(reviewed.canonical_bytes()),
    )
    .map_err(|_| error("CAPITAL_OPERATOR_REVIEW_COMMIT_UNCONFIRMED"))
}

/// Sign off on exact grant or revoke requests through the private local operator CLI.
/// Review storage is atomic across a batch. Dispatch receipts come from each owner.
pub fn capital_operator_command(action: &str, stdin: impl Read) -> Result<Json> {
    if !matches!(action, "grant" | "revoke" | "delegate") {
        return Err(error("UNKNOWN_CAPITAL_OPERATOR_COMMAND"));
    }
    let revoke = action == "revoke";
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
        let _edit = store.edit_lock()?;
        let entries = if revoke {
            vec![member(&store, &document.0, true)?]
        } else {
            fields(&document.0, &["batch_id", "asset_limits", "lanes"])?;
            let rows = document
                .0
                .get("lanes")
                .and_then(Json::as_array)
                .filter(|rows| !rows.is_empty() && rows.len() <= MAX_MEMBERS)
                .ok_or_else(|| error("CAPITAL_REVIEW_LANES_REQUIRED"))?;
            rows.iter()
                .map(|row| member(&store, row, false))
                .collect::<Result<Vec<_>>>()?
        };
        let batch = if revoke {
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
        record_reviews(&store, &entries, batch)?;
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
                revision: 1,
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
