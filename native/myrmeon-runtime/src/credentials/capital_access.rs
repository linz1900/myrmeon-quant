//! Operator-issued bearer capabilities for one task of a durable capital grant.
//! The Service resolves allocation ownership from Core for every restricted request.
use super::{capital, error, fields, object, parse, storage, Store};
use crate::service::ServiceConfig;
use myrmeon_core::capital::{CapitalGrant, CapitalGrantRef};
use myrmeon_core::error::Result;
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use std::collections::BTreeSet;
use std::io;
use zeroize::Zeroizing;

pub(crate) const ROLE: &str = "CAPITAL_AGENT";
pub const CLIENT_SCHEMA: &str = "myrmeon-capital-capability/1";
const STORE_SCHEMA: &str = "myrmeon-capital-capability-store/1";

#[derive(Debug, Clone)]
pub(crate) struct Capability {
    pub(crate) principal: String,
    pub(crate) grant: CapitalGrantRef,
    pub(crate) task_id: String,
    pub(crate) use_contracts: bool,
    pub(crate) manage: bool,
    pub(crate) risk_select:bool,
    allocations: BTreeSet<String>,
    instruments: BTreeSet<String>,
    expires_at_ms: u64,
    credential_binding: Digest,
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

impl Capability {
    fn parse(row: &Json) -> Result<Self> {
        let principal = row.str_field("principal")?;
        let grant_id = row.str_field("grant_id")?;
        let task = row.str_field("task_id")?;
        let generation = row.uint_field("grant_generation")?;
        let expires_at_ms = row.uint_field("expires_at_ms")?;
        let use_contracts = row.bool_field("use_contracts")?;
        let manage = row.bool_field("manage")?;
        let risk_select=row.config_bool("risk_select")?.unwrap_or(false);
        let allocations = id_set(row, "allocation_ids")?;
        let instruments = id_set(row, "instruments")?;
        if !identifier(principal) || !identifier(grant_id) || !identifier(task) || generation == 0
            || !use_contracts && !manage && !risk_select || !live_time(expires_at_ms)
        {
            return Err(error("CAPITAL_CAPABILITY_INVALID_SCOPE"));
        }
        Ok(Self { principal: principal.into(), grant: CapitalGrantRef { grant_id: grant_id.into(), generation },
            task_id: task.into(), use_contracts, manage, risk_select, allocations, instruments, expires_at_ms,
            credential_binding: Digest::parse_hex(row.str_field("credential_binding")?)? })
    }

    pub(crate) fn covers(&self, grant: &CapitalGrant) -> bool {
        let now = (crate::jsonutil::now_ns().max(0) / 1_000_000) as u64;
        // A v1 bearer has no authority over a revolving desk, even if all
        // identifiers on a replacement grant match the old pool.
        grant.desk_source.is_none() && !grant.has_disabled_limit()
            && now < self.expires_at_ms && grant.contains_time(now)
            && self.grant == grant.grant && self.principal == grant.principal
            && self.credential_binding == grant.credential_binding && grant.task_limits.contains_key(&self.task_id)
            // An empty bearer list adds no restriction. A legacy grant with
            // no approved routes cannot establish any delegation, even for
            // task-level commands that carry no instrument of their own.
            && grant.instruments.iter().any(|route| self.permits_instrument(route.as_str()))
    }

    pub(crate) fn permits_allocation(&self, id: &str) -> bool {
        self.allocations.is_empty() || self.allocations.contains(id)
    }

    pub(crate) fn permits_instrument(&self, instrument: &str) -> bool {
        self.instruments.is_empty() || self.instruments.contains(instrument)
    }
}

fn id_set(row: &Json, field: &str) -> Result<BTreeSet<String>> {
    let list = row.get(field).and_then(Json::as_array).filter(|rows| rows.len() <= 64)
        .ok_or_else(|| error("CAPITAL_CAPABILITY_INVALID_LIMIT_LIST"))?;
    let mut values = BTreeSet::new();
    for item in list {
        let id = item.as_str().filter(|id| identifier(id)).ok_or_else(|| error("CAPITAL_CAPABILITY_INVALID_ID"))?;
        if !values.insert(id.to_owned()) {
            return Err(error("CAPITAL_CAPABILITY_DUPLICATE_LIMIT"));
        }
    }
    Ok(values)
}

fn live_time(expiry: u64) -> bool {
    expiry > (crate::jsonutil::now_ns().max(0) / 1_000_000) as u64
}

fn read_store(store: &Store) -> Result<Json> {
    storage::private_directory(&store.path, false).map_err(|_| error("CAPITAL_CAPABILITY_STORE_UNAVAILABLE"))?;
    let document = match storage::read(&store.path.join("capital-capabilities.sec")) {
        Ok(bytes) => parse(&bytes)?.0.clone(),
        Err(reason) if reason.kind() == io::ErrorKind::NotFound => return Ok(Json::object()
            .set("schema", Json::str(STORE_SCHEMA)).set("capabilities", Json::object())),
        Err(_) => return Err(error("CAPITAL_CAPABILITY_STORE_UNAVAILABLE")),
    };
    if document.str_field("schema") != Ok(STORE_SCHEMA) {
        return Err(error("CAPITAL_CAPABILITY_STORE_INVALID"));
    }
    Ok(document)
}

fn key(token: &str) -> String { Digest::of(token.as_bytes()).hex() }

// Only the isolated loopback fixture exercises bearer delegation. A
// configured exchange account cannot issue or reuse a task capability.
pub(crate) fn require_delegable_source(_lane: &ServiceConfig) -> Result<()> {
    #[cfg(feature = "capital-controlled-fixtures")]
    if _lane.mode == myrmeon_core::ids::Mode::LiveControlled
        && _lane.capital_fixture.is_some()
        && _lane.opening_book == Some(crate::service::OpeningBook::ControlledFixture)
    {
        return Ok(());
    }
    Err(error("CAPITAL_DELEGATION_NOT_AUTHORIZED"))
}

pub(crate) fn authenticate(config: &ServiceConfig, token: &str) -> Result<Capability> {
    authenticate_in(config, token, Store::local)
}

pub(super) fn authenticate_in(
    config: &ServiceConfig, token: &str, open_store: impl FnOnce() -> Result<Store>,
) -> Result<Capability> {
    require_delegable_source(config)?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(error("CAPITAL_CAPABILITY_REQUIRED"));
    }
    let store = open_store()?;
    let document = read_store(&store)?;
    let row = document.get("capabilities").and_then(|rows| rows.get(&key(token)))
        .ok_or_else(|| error("CAPITAL_CAPABILITY_REQUIRED"))?;
    let capability = Capability::parse(row)?;
    if row.str_field("timeline")? != config.timeline || capability.credential_binding != capital::capital_credential_binding_in(&store, config)? {
        return Err(error("CAPITAL_CAPABILITY_OWNER_MISMATCH"));
    }
    Ok(capability)
}

pub(super) fn issue(
    lane: &ServiceConfig, request: &Json, open_store: impl FnOnce() -> Result<Store>,
) -> Result<Json> {
    require_delegable_source(lane)?;
    let store = open_store()?;
    let _edit = store.edit_lock()?;
    let binding = capital::capital_credential_binding_in(&store, lane)?;
    fields(request, &["principal", "grant_id", "grant_generation", "task_id", "allocation_ids", "instruments", "use_contracts", "manage", "risk_select", "expires_at_ms"])?;
    let row = request.clone().set("timeline", Json::str(&lane.timeline)).set("credential_binding", Json::str(binding.hex()));
    let capability = Capability::parse(&row)?;
    if capability.instruments.iter().any(|instrument| instrument != &lane.instrument && !lane.spot_instruments.contains_key(instrument)) {
        return Err(error("CAPITAL_CAPABILITY_INSTRUMENT_OUTSIDE_LANE"));
    }
    let mut random = Zeroizing::new([0_u8; 32]);
    getrandom::fill(random.as_mut()).map_err(|_| error("CAPITAL_CAPABILITY_RANDOMNESS_UNAVAILABLE"))?;
    let token = Zeroizing::new(myrmeon_core::sha256::hex(random.as_ref()));
    let boot = myrmeon_platform::clock::boot_namespace(&lane.boot_file)
        .map_err(|_| error("CAPITAL_CONTROL_BOOT_UNAVAILABLE"))?;
    let mut document = read_store(&store)?;
    let rows = object(&mut document)?.get_mut("capabilities").ok_or_else(|| error("CAPITAL_CAPABILITY_STORE_INVALID"))?;
    let rows = object(rows)?;
    rows.retain(|_, row| row.uint_field("expires_at_ms").is_ok_and(live_time));
    if rows.insert(key(&token), row).is_some() {
        return Err(error("CAPITAL_CAPABILITY_COLLISION"));
    }
    storage::replace(&store.path.join("capital-capabilities.sec"), Zeroizing::new(document.canonical_bytes()))
        .map_err(|_| error("CAPITAL_CAPABILITY_STORE_COMMIT_UNCONFIRMED"))?;
    Ok(request.clone().set("schema", Json::str(CLIENT_SCHEMA)).set("token", Json::str(token.as_str()))
        .set("control_addr", Json::str(&lane.bind)).set("boot_namespace", Json::str(boot))
        .set("timeline", Json::str(&lane.timeline)).set("mode", Json::str(lane.mode.as_str()))
        .set("scope", Json::str(lane.scope.as_str())))
}

#[cfg(test)]
pub(crate) fn simulated_capability(row: &Json) -> Result<Capability> {
    Capability::parse(row)
}

#[cfg(test)]
#[test]
fn t25_capability_needs_a_current_instrument_intersection() {
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    let expiry = crate::jsonutil::now_ns() / 1_000_000 + 60_000;
    let fields = Json::parse(r#"{"grant_id":"owner","grant_generation":1,
        "principal":"private-operator","task_id":"desktop","allocation_ids":[],
        "manage":true,"use_contracts":true,"risk_select":true}"#).unwrap()
        .set("expires_at_ms", Json::int(expiry))
        .set("credential_binding", Json::str(Digest::of(b"t25-intersection").hex()));
    let command = Json::parse(r#"{"action":"AUTHORIZE","command_id":"authorize",
        "grant_id":"owner","grant_generation":1,"principal":"private-operator",
        "principal_limit":"50","instruments":["BTCUSDT"],
        "task_limits":{"desktop":{"max_principal":"50","allow_additional_principal":false}}}"#).unwrap()
        .set("expires_at_ms", Json::int(expiry))
        .set("credential_binding", fields.get("credential_binding").unwrap().clone());
    let CapitalAction::Authorize(mut grant) = CapitalCommand::from_json(&command).unwrap().action
        else { unreachable!() };
    let cap = |names: &[&str]| Capability::parse(&fields.clone().set("instruments",
        Json::array(names.iter().map(|name| Json::str(*name)).collect()))).unwrap();
    let eth = cap(&["ETHUSDT"]);
    assert!(!eth.covers(&grant));
    assert!(cap(&[]).covers(&grant));
    assert!(cap(&["BTCUSDT"]).covers(&grant));
    assert!(cap(&["ETHUSDT", "BTCUSDT"]).covers(&grant));
    grant.instruments.insert(myrmeon_core::ids::InstrumentId::new("ETHUSDT").unwrap());
    assert!(eth.covers(&grant));
    assert!(!eth.permits_instrument("BTCUSDT"));
    grant.instruments.clear();
    assert!(!eth.covers(&grant));
    assert!(!cap(&[]).covers(&grant));
}
