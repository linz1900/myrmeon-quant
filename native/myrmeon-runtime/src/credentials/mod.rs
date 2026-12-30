//! Trusted local account configuration. This module exposes a closed public projection;
//! only the trading service receives a credential lease.
use crate::jsonutil;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::ids::{Digest, Product};
use myrmeon_core::json::Json;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use zeroize::{Zeroize, Zeroizing};

mod storage;
mod observations;
mod capital;
pub(crate) mod capital_access;
pub use capital::capital_operator_command;
pub(crate) use capital::{capital_credential_binding, verify_capital_operator};
pub mod setup;
#[cfg(test)]
mod tests;

const SCHEMA: &str = "myrmeon-local-credentials/1";
const MAX_COMMAND: u64 = 16 * 1024;
const MAX_ACCOUNTS: usize = 128;
const CONTROLLED: &str = "LIVE_CONTROLLED";
const CONFIGURED: &str = "CONFIGURED";

fn error(code: &'static str) -> EconError {
    EconError::InvalidInput(code.into())
}

struct SecretJson(Json);

impl Drop for SecretJson {
    fn drop(&mut self) {
        clear(&mut self.0);
    }
}

pub(crate) fn clear(value: &mut Json) {
    match value {
        Json::Str(s) => s.zeroize(),
        Json::Array(items) => items.iter_mut().for_each(clear),
        Json::Object(values) => {
            for (mut key, mut value) in std::mem::take(values) {
                key.zeroize();
                clear(&mut value);
            }
        }
        _ => {}
    }
}

fn string<'a>(value: &'a Json, field: &str) -> Result<&'a str> {
    value
        .str_field(field)
        .map_err(|_| error("INVALID_CREDENTIAL_FIELD"))
}

fn revision(value: &Json, field: &str) -> Result<i64> {
    let revision = value
        .int_field(field)
        .map_err(|_| error("INVALID_CREDENTIAL_REVISION"))?;
    if revision < 0 {
        return Err(error("INVALID_CREDENTIAL_REVISION"));
    }
    Ok(revision)
}

fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn bounded_ascii(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_graphic())
}

fn token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

fn hex(value: &str, width: usize) -> bool {
    value.len() == width && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn wallet_address(value: &str) -> bool {
    value.strip_prefix("0x").is_some_and(|v| hex(v, 40))
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn fields(value: &Json, expected: &[&str]) -> Result<()> {
    let map = value
        .as_object()
        .ok_or_else(|| error("INVALID_CREDENTIAL_COMMAND"))?;
    if map.len() != expected.len() || !expected.iter().all(|k| map.contains_key(*k)) {
        return Err(error("INVALID_CREDENTIAL_FIELDS"));
    }
    Ok(())
}

fn signature(venue: &str, product: &str) -> Result<&'static str> {
    match (venue, product) {
        ("binance", "SPOT" | "PERP") => Ok("HMAC_SHA256"),
        ("polymarket", "PREDICTION_CLAIM") => Ok("EOA"),
        _ => Err(error("UNSUPPORTED_CREDENTIAL_PRODUCT")),
    }
}

fn binding(request: &Json) -> Result<Json> {
    let venue = string(request, "venue")?;
    let product = string(request, "product")?;
    let environment = string(request, "environment")?;
    let default_signature = signature(venue, product)?;
    let sig = string(request, "signature_type")?;
    let has_signer = request.get("signer_address").is_some();
    if (sig != default_signature || has_signer) && venue != "polymarket" {
        return Err(error("UNSUPPORTED_CREDENTIAL_SIGNATURE_TYPE"));
    }
    if !matches!(environment, CONTROLLED | "TESTNET" | "LIVE") {
        return Err(error("INVALID_CREDENTIAL_ENVIRONMENT"));
    }
    let scope = string(request, "account_scope")?;
    let scope = match product {
        "SPOT"
            if scope
                .parse::<i64>()
                .is_ok_and(|n| n > 0 && n.to_string() == scope) =>
        {
            scope.into()
        }
        "PERP" if token(scope, 64) => scope.into(),
        "PREDICTION_CLAIM" if wallet_address(scope) => scope.to_ascii_lowercase(),
        _ => return Err(error("INVALID_VENUE_ACCOUNT_SCOPE")),
    };
    let mut binding = Json::object().set("venue", Json::str(venue)).set("product", Json::str(product))
        .set("environment", Json::str(environment)).set("account_scope", Json::str(scope))
        .set("signature_type", Json::str(sig));
    if has_signer {
        let signer = string(request, "signer_address")?;
        if !wallet_address(signer) { return Err(error("INVALID_VENUE_SIGNER_ADDRESS")); }
        binding = binding.set("signer_address", Json::str(signer.to_ascii_lowercase()));
    }
    if venue == "polymarket" {
        #[cfg(feature = "polymarket-native")]
        crate::polymarket::wallet::Wallet::configured(&binding)?;
        #[cfg(not(feature = "polymarket-native"))]
        if sig != default_signature || has_signer {
            return Err(error("UNSUPPORTED_CREDENTIAL_SIGNATURE_TYPE"));
        }
    }
    Ok(binding)
}

fn check_material(bind: &Json, material: &Json) -> Result<()> {
    let controlled = string(bind, "environment")? == CONTROLLED;
    if string(bind, "venue")? == "binance" {
        fields(material, &["api_key", "hmac_secret"])?;
        let key = string(material, "api_key")?;
        let secret = string(material, "hmac_secret")?;
        if !token(key, 128)
            || !bounded_ascii(secret, 256)
            || controlled && (!key.starts_with("fixture-") || !secret.starts_with("fixture-"))
        {
            return Err(error("INVALID_BINANCE_CREDENTIAL_MATERIAL"));
        }
    } else {
        let signer = if controlled {
            "wallet_seed"
        } else {
            "private_key"
        };
        fields(material, &["api_key", "api_secret", "passphrase", signer])?;
        let seed = string(material, signer)?;
        #[cfg(feature = "polymarket-native")]
        if bind.get("signer_address").is_some() {
            use crate::polymarket::{clob::live_key, signing::eoa_address, wallet::Wallet};
            let derived = if controlled {
                let hash = zeroize::Zeroizing::new(*Digest::of(seed.as_bytes()).as_bytes());
                k256::ecdsa::SigningKey::from_slice(&*hash).map_err(|_| error("INVALID_POLYMARKET_CREDENTIAL_MATERIAL"))?
            } else {
                live_key(seed)?
            };
            if eoa_address(&derived) != Wallet::configured(bind)?.signer {
                return Err(error("POLYMARKET_SIGNER_KEY_MISMATCH"));
            }
        }
        let secret = string(material, "api_secret")?;
        let phrase = string(material, "passphrase")?;
        if !uuid(string(material, "api_key")?)
            || !bounded_ascii(secret, 256)
            || !bounded_ascii(phrase, 256)
            || controlled
                && !(seed.starts_with("fixture-")
                    && phrase.starts_with("fixture-")
                    && secret.starts_with("fixture-")
                    && token(seed, 128))
            || !controlled && !hex(seed.strip_prefix("0x").unwrap_or(seed), 64)
        {
            return Err(error("INVALID_POLYMARKET_CREDENTIAL_MATERIAL"));
        }
    }
    Ok(())
}

fn parse(bytes: &[u8]) -> Result<SecretJson> {
    let source = std::str::from_utf8(bytes).map_err(|_| error("INVALID_CREDENTIAL_JSON"))?;
    Json::parse(source)
        .map(SecretJson)
        .map_err(|_| error("INVALID_CREDENTIAL_JSON"))
}

fn object(value: &mut Json) -> Result<&mut BTreeMap<String, Json>> {
    match value {
        Json::Object(map) => Ok(map),
        _ => Err(error("INVALID_CREDENTIAL_CATALOGUE")),
    }
}

struct Catalog(SecretJson);

impl Catalog {
    fn empty() -> Self {
        Self(SecretJson(
            Json::object()
                .set("schema", Json::str(SCHEMA))
                .set("accounts", Json::object()),
        ))
    }

    fn rows(&self) -> Result<&BTreeMap<String, Json>> {
        self.0
            .0
            .get("accounts")
            .and_then(Json::as_object)
            .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))
    }

    fn rows_mut(&mut self) -> Result<&mut BTreeMap<String, Json>> {
        object(
            object(&mut self.0.0)?
                .get_mut("accounts")
                .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?,
        )
    }
}

struct Store {
    path: PathBuf,
}

impl Store {
    fn local() -> Result<Self> {
        #[cfg(windows)]
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(unix)]
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".local").join("share"))
            });
        let base = base
            .filter(|p| p.is_absolute())
            .ok_or_else(|| error("PRIVATE_CREDENTIAL_DIRECTORY_UNAVAILABLE"))?;
        Ok(Self {
            path: base.join("Myrmeon-credentials"),
        })
    }

    fn read(&self) -> Result<Catalog> {
        match storage::private_directory(&self.path, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Catalog::empty()),
            Err(_) => return Err(error("UNSAFE_CREDENTIAL_DIRECTORY")),
            Ok(()) => {}
        }
        let doc = match storage::read(&self.path.join("catalogue.sec")) {
            Ok(bytes) => parse(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Catalog::empty()),
            Err(_) => return Err(error("CREDENTIAL_CATALOGUE_UNREADABLE")),
        };
        if doc.0.str_field("schema") != Ok(SCHEMA) {
            return Err(error("INVALID_CREDENTIAL_CATALOGUE"));
        }
        Ok(Catalog(doc))
    }

    fn save(&self, doc: &Catalog) -> Result<()> {
        storage::replace(
            &self.path.join("catalogue.sec"),
            Zeroizing::new(doc.0.0.canonical_bytes()),
        )
        .map_err(|_| error("CREDENTIAL_COMMIT_UNCONFIRMED"))
    }

    fn lock(&self, name: &str, reason: &'static str) -> Result<File> {
        let lock =
            storage::lock(&self.path.join(name)).map_err(|_| error("UNSAFE_CREDENTIAL_LEASE"))?;
        lock.try_lock().map_err(|_| error(reason))?;
        Ok(lock)
    }

    fn edit_lock(&self) -> Result<File> {
        storage::private_directory(&self.path, true)
            .map_err(|_| error("UNSAFE_CREDENTIAL_DIRECTORY"))?;
        self.lock("catalogue.lock", "CREDENTIAL_CATALOGUE_BUSY")
    }

    // The verified account scope is a UID, wallet or funding address.
    // Symbols, logical run names, API keys and credential revisions never split it.
    fn funds_lock(&self, binding: &Json) -> Result<File> {
        let scope = Digest::of_json(&Json::array(vec![
            Json::str("myrmeon-funds/1"),
            Json::str(string(binding, "environment")?),
            Json::str(string(binding, "venue")?),
            Json::str(string(binding, "product")?),
            Json::str(string(binding, "account_scope")?),
        ]));
        self.lock(&format!("funds-{}.lock", scope.hex()), "SHARED_FUNDS_WRITER_IN_USE")
    }

    fn account_lock(&self, account: &str) -> Result<File> {
        self.lock(
            &format!("account-{account}.lock"),
            "ACCOUNT_IN_USE_STOP_AND_EXIT",
        )
    }
}

fn slot_list(row: &Json) -> Result<&Vec<Json>> {
    row.get("slots")
        .and_then(Json::as_array)
        .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))
}

fn view(id: &str, row: &Json) -> Result<Json> {
    let bind = row
        .get("binding")
        .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
    let environment = string(bind, "environment")?;
    let active_revision = revision(row, "revision")?;
    let verified_at = slot_list(row)?
        .iter()
        .find(|slot| slot.int_field("revision") == Ok(active_revision))
        .and_then(|slot| slot.get("last_verified_at_ns"))
        .cloned()
        .unwrap_or(Json::Null);
    let verification = if environment == "LIVE" && verified_at != Json::Null {
        "LIVE_ACCOUNT_READ_VERIFIED"
    } else if environment == "TESTNET" {
        "TESTNET_UNSUPPORTED"
    } else if verified_at == Json::Null {
        "NOT_TESTED"
    } else {
        "CONTROLLED_ACCOUNT_VERIFIED"
    };
    Ok(Json::object()
        .set("account_id", Json::str(id))
        .set("credential_ref", Json::str(id))
        .set("venue", Json::str(string(bind, "venue")?))
        .set("product", Json::str(string(bind, "product")?))
        .set("environment", Json::str(environment))
        .set("account_scope", Json::str("********"))
        .set("signature_type", Json::str(string(bind, "signature_type")?))
        .set("revision", Json::int(active_revision))
        .set("state", Json::str(string(row, "state")?))
        .set("verification", Json::str(verification))
        .set("live_enabled", Json::Bool(environment == "LIVE" && string(row,"state")? == CONFIGURED && slot_list(row)?.iter().any(|slot| slot.int_field("revision") == Ok(active_revision) && slot.get("approved_lane_sha256").and_then(Json::as_str).is_some())))
        .set(
            "production_endpoint",
            crate::native_http::ProductionVenue::from_product(
                string(bind, "venue")?,
                string(bind, "product")?,
            )
            .map(|site| Json::str(site.host()))
            .unwrap_or(Json::Null),
        )
        .set("updated_at_ns", Json::int(row.int_field("updated_at_ns")?))
        .set("last_verified_at_ns", verified_at)
        .set(
            "reconciliation_retained",
            Json::Bool(
                !slot_list(row)?.is_empty()
                    && (string(row, "state")? != CONFIGURED || slot_list(row)?.len() > 1),
            ),
        ))
}

fn acknowledge(id: &str, command: &str, row: &Json) -> Result<Json> {
    Ok(Json::object()
        .set("ok", Json::Bool(true))
        .set("command_id", Json::str(command))
        .set("account", view(id, row)?))
}

fn status(store: &Store) -> Result<Json> {
    let catalogue = store.read()?;
    let views = catalogue
        .rows()?
        .iter()
        .map(|(id, row)| {
            // Only the local status command needs a path. Do not expose the
            // registry via ordinary acknowledgements or read-only snapshots.
            let slots = slot_list(row)?;
            let active = revision(row, "revision")?;
            let current = slots.iter().find(|slot| slot.int_field("revision") == Ok(active));
            let registered = slots.iter().rev().find(|slot| slot.get("service_config").is_some());
            let get = |key: &str| registered.and_then(|s| s.get(key)).cloned().unwrap_or(Json::Null);
            Ok(view(id, row)?
                .set("approved_lane_sha256", current.and_then(|s| s.get("approved_lane_sha256")).cloned().unwrap_or(Json::Null))
                .set("service_config", get("service_config"))
                .set("registered_lane_sha256", get("approved_lane_sha256"))
                .set("registered_revision", get("revision"))
                .set("registered_risk_domain", get("registered_risk_domain")))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Json::object()
        .set("ok", Json::Bool(true))
        .set("accounts", Json::array(views))
        .set(
            "at_rest",
            Json::str(if cfg!(windows) {
                "USER_DPAPI"
            } else {
                "PRIVATE_FILE_PERMISSIONS"
            }),
        ))
}

fn conflict(
    rows: &BTreeMap<String, Json>,
    account: &str,
    bind: &Json,
    material: &Json,
) -> Result<()> {
    let api_key = string(material, "api_key")?;
    let venue = string(bind, "venue")?;
    let environment = string(bind, "environment")?;
    for (other_id, other) in rows {
        if other_id == account {
            continue;
        }
        let other_bind = other
            .get("binding")
            .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
        if string(other_bind, "environment")? != environment
            || string(other_bind, "venue")? != venue
            || string(other_bind, "product")? != string(bind, "product")?
        {
            continue;
        }
        let duplicate_key = slot_list(other)?.iter().any(|slot| {
            slot.get("material")
                .and_then(|v| v.get("api_key"))
                .and_then(Json::as_str)
                == Some(api_key)
        });
        if duplicate_key || other_bind.get("account_scope") == bind.get("account_scope") {
            return Err(error("DUPLICATE_VENUE_ACCOUNT_BINDING"));
        }
    }
    Ok(())
}

// Verification is an operator-only read. Keep the per-account lease across the
// request, but release the catalogue before network I/O so other accounts can progress.
fn verify_live(
    store: &Store, request: &Json,
    observe: impl FnOnce(&Json, &Json) -> Result<String>,
) -> Result<Json> {
    if request.get("service_config").is_some() {
        fields(request, &["account_id", "expected_revision", "service_config"])?;
    } else {
        fields(request, &["account_id", "expected_revision"])?;
    }
    let id_value = string(request, "account_id")?;
    let expected = revision(request, "expected_revision")?;
    if !id(id_value) || expected == 0 { return Err(error("INVALID_CREDENTIAL_REFERENCE")); }
    let (_account, bind, material) = {
        let _edit = store.edit_lock()?;
        let lease = store.account_lock(id_value)?;
        let catalogue = store.read()?;
        let row = catalogue.rows()?.get(id_value).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
        if revision(row, "revision")? != expected || string(row, "state")? != CONFIGURED {
            return Err(error("STALE_CREDENTIAL_REVISION"));
        }
        let bind = row.get("binding").ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
        if string(bind, "environment")? == "TESTNET" { return Err(error("TESTNET_UNSUPPORTED")); }
        if string(bind, "environment")? != "LIVE" { return Err(error("LIVE_ACCOUNT_REQUIRED")); }
        let material = slot_list(row)?.iter().find(|s| s.int_field("revision") == Ok(expected))
            .and_then(|s| s.get("material")).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
        check_material(bind, material)?;
        (lease, bind.clone(), SecretJson(material.clone()))
    };
    let observed = Zeroizing::new(observe(&bind, &material.0)?);
    if observed.as_str() != string(&bind, "account_scope")? { return Err(error("NATIVE_VENUE_ACCOUNT_SCOPE_MISMATCH")); }
    drop(material);
    let _edit = store.edit_lock()?;
    let mut catalogue = store.read()?;
    let row = catalogue.rows_mut()?.get_mut(id_value).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    if revision(row, "revision")? != expected || row.get("binding") != Some(&bind) { return Err(error("STALE_CREDENTIAL_REVISION")); }
    let Some(Json::Array(slots)) = object(row)?.get_mut("slots") else { return Err(error("INVALID_CREDENTIAL_CATALOGUE")); };
    let slot = slots.iter_mut().find(|s| s.int_field("revision") == Ok(expected)).ok_or_else(|| error("STALE_CREDENTIAL_REVISION"))?;
    object(slot)?.insert("last_verified_at_ns".into(), Json::int(jsonutil::now_ns()));
    let receipt = view(id_value, row)?;
    store.save(&catalogue)?;
    Ok(receipt)
}

/// A local operator binds this revision to the exact immutable lane configuration.
fn authorize_live(store: &Store, request: &Json, lane: &crate::service::ServiceConfig) -> Result<Json> {
    let account = string(request, "account_id")?;
    let expected = revision(request, "expected_revision")?;
    let digest = lane.live_config_digest.ok_or_else(|| error("LIVE_CONFIG_REQUIRED"))?;
    if account != lane.account || !id(account) || expected <= 0
        || (lane.execution_authorizations.is_empty() && !lane.has_manual_book())
    {
        return Err(error("LIVE_CONFIG_ACCOUNT_AND_EXECUTION_GRANTS_REQUIRED"));
    }
    let initial = match request.get("initial_or_same") {
        None => false,
        Some(Json::Bool(value)) => *value,
        _ => return Err(error("INVALID_INITIAL_APPROVAL_MODE")),
    };
    let path = std::path::absolute(string(request, "service_config")?)
        .map_err(|_| error("LIVE_SERVICE_PATH_REQUIRED"))?;
    // The approved source must still be the document we parsed.
    let original = SecretJson(jsonutil::load(&path)?);
    if Digest::of_json(&original.0) != digest {
        return Err(error("LIVE_SERVICE_CONFIGURATION_CHANGED"));
    }
    // The desktop reviews a temporary sibling copy. Only register its
    // durable source after independently checking the same approved bytes.
    let path = if path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str())
        .is_some_and(|name| name.starts_with(".live-review-"))
    {
        let durable = lane.ready_file.with_file_name("service.json");
        if !durable.is_absolute() || path.parent().and_then(|p| p.parent()) != durable.parent()
            || Digest::of_json(&SecretJson(jsonutil::load(&durable)?).0) != digest
        {
            return Err(error("LIVE_SERVICE_CONFIGURATION_CHANGED"));
        }
        durable
    } else {
        path
    };
    let path = path.to_str().ok_or_else(|| error("LIVE_SERVICE_PATH_REQUIRED"))?;
    commit_approval(store, account, expected, &lane.venue_name, lane.product, digest,
        initial, Some((path, &lane.risk_domain)))
}

#[cfg(any(feature = "interval", test))]
fn authorize_revision(store: &Store, account: &str, expected: i64, venue: &str, product: Product, digest: Digest) -> Result<Json> {
    approve_lane(store, account, expected, venue, product, digest, false)
}

#[cfg(any(feature = "interval", test))]
fn approve_lane(store: &Store, account: &str, expected: i64, venue: &str, product: Product, digest: Digest, initial: bool) -> Result<Json> {
    commit_approval(store, account, expected, venue, product, digest, initial, None)
}

fn commit_approval(store: &Store, account: &str, expected: i64, venue: &str, product: Product,
                   digest: Digest, initial: bool,
                   registry: Option<(&str, &str)>) -> Result<Json> {
    let _edit = store.edit_lock()?;
    let _lock = store.account_lock(account)?;
    let mut catalogue = store.read()?;
    let row = catalogue.rows_mut()?.get_mut(account).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    if revision(row, "revision")? != expected || string(row, "state")? != CONFIGURED {
        return Err(error("STALE_CREDENTIAL_REVISION"));
    }
    let bind = row.get("binding").ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
    if string(bind,"venue")? != venue || string(bind,"product")? != product.as_str()
        || string(bind,"environment")? != "LIVE" { return Err(error("LIVE_CREDENTIAL_SCOPE_MISMATCH")); }
    let Some(Json::Array(slots)) = object(row)?.get_mut("slots") else { return Err(error("INVALID_CREDENTIAL_CATALOGUE")); };
    let slot = slots.iter_mut().find(|slot| slot.int_field("revision") == Ok(expected)).ok_or_else(|| error("STALE_CREDENTIAL_REVISION"))?;
    if slot.get("last_verified_at_ns").and_then(Json::as_i64).is_none() { return Err(error("LIVE_ACCOUNT_READ_VERIFICATION_REQUIRED")); }
    // An onboarding race must never replace the existing economic owner.
    if slot.get("approved_lane_sha256").is_some() {
        if slot.str_field("approved_lane_sha256")? != digest.hex() {
            return Err(error("LIVE_LANE_ALREADY_BOUND"));
        }
        if initial && registry.is_none() {
            return Ok(view(account, row)?.set("approved_lane_sha256", Json::str(digest.hex())));
        }
    }
    let slot = object(slot)?;
    if let Some((path, domain)) = registry {
        slot.insert("service_config".into(), Json::str(path));
        slot.insert("registered_risk_domain".into(), Json::str(domain));
    } else {
        slot.remove("service_config");
        slot.remove("registered_risk_domain");
    }
    slot.insert("approved_lane_sha256".into(), Json::str(digest.hex()));
    let receipt = view(account, row)?.set("approved_lane_sha256", Json::str(digest.hex()));
    store.save(&catalogue)?;
    Ok(receipt)
}

fn observe_live_account(bind: &Json, material: &Json, timing: crate::binance::NetworkTiming) -> Result<String> {
    match string(bind, "venue")? {
        "binance" => crate::binance::verify_live_identity(Product::parse(string(bind, "product")?)?,
            string(material, "api_key")?, string(material, "hmac_secret")?, timing),
        #[cfg(feature="polymarket-native")]
        "polymarket" => crate::polymarket::clob::verify_live_identity(bind, material),
        _ => Err(error("UNSUPPORTED_LIVE_ACCOUNT_VERIFICATION")),
    }
}

pub(crate) fn read_observed(data: Json) -> Json {
    Json::object().set("status", Json::str("OBSERVED")).set("data", data)
}

pub(crate) fn read_unavailable(reason: &str) -> Json {
    Json::object().set("status", Json::str("UNAVAILABLE")).set("reason", Json::str(reason))
}

fn live_account_snapshot(bind: &Json, material: &Json) -> Result<Json> {
    live_account_snapshot_with_timing(bind, material, Default::default())
}

fn live_account_snapshot_with_timing(bind: &Json, material: &Json, timing: crate::binance::NetworkTiming) -> Result<Json> {
    match string(bind, "venue")? {
        "binance" => crate::binance::read_live_account(Product::parse(string(bind, "product")?)?,
            string(material, "api_key")?, string(material, "hmac_secret")?, timing),
        #[cfg(feature="polymarket-native")]
        "polymarket" => crate::polymarket::clob::read_live_account(bind, material),
        _ => Err(error("UNSUPPORTED_LIVE_ACCOUNT_VERIFICATION")),
    }
}

fn observed_identity(snapshot: &Json) -> Option<&str> {
    snapshot.get("identity")?.get("data")?.as_str()
}

fn live_material<'a>(catalogue: &'a Catalog, account: &str) -> Result<(&'a Json, &'a Json, i64)> {
    if !id(account) {
        return Err(error("INVALID_CREDENTIAL_REFERENCE"));
    }
    let row = catalogue.rows()?.get(account).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    let binding = row.get("binding").ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
    if string(binding, "environment")? != "LIVE" || string(row, "state")? != CONFIGURED {
        return Err(error("CONFIGURED_LIVE_ACCOUNT_REQUIRED"));
    }
    let revision = revision(row, "revision")?;
    let material = slot_list(row)?.iter().find(|slot| slot.int_field("revision") == Ok(revision))
        .and_then(|slot| slot.get("material"))
        .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    check_material(binding, material)?;
    Ok((binding, material, revision))
}

pub fn read_fees(account: &str, expected: i64, symbol: &str) -> Result<Json> {
    fees_in(&Store::local()?, account, expected, symbol, crate::binance::read_live_fees)
}

fn fees_in(store: &Store, account: &str, expected: i64, symbol: &str,
    lookup: impl FnOnce(Product, &str, &str, &str, &str) -> Result<i64>) -> Result<Json> {
    myrmeon_core::ids::InstrumentId::new(symbol)?;
    let catalogue = store.read()?;
    let (binding, material, revision) = live_material(&catalogue, account)?;
    if revision != expected || expected <= 0 || string(binding, "venue")? != "binance" {
        return Err(error("BINANCE_FEE_BINDING_MISMATCH"));
    }
    let product = Product::parse(string(binding, "product")?)?;
    let bps = lookup(product, string(material, "api_key")?, string(material, "hmac_secret")?,
        string(binding, "account_scope")?, symbol).map_err(|err| match &err {
            EconError::InvalidInput(msg) if msg.starts_with("Binance account read refused: GET ") => err,
            EconError::InvalidInput(msg) if matches!(msg.as_str(), "BINANCE_IDENTITY_MISMATCH" | "BINANCE_COMMISSION_SYMBOL_MISMATCH" | "BINANCE_FEE_IDENTITY_UNAVAILABLE" | "BINANCE_FEE_QUERY_UNAVAILABLE" | "BINANCE_FEE_FORMAT") => err,
            _ => error("BINANCE_FEE_UNAVAILABLE"),
        })?;
    let latest = store.read()?;
    if live_material(&latest, account)? != (binding, material, revision) {
        return Err(error("BINANCE_FEE_BINDING_MISMATCH"));
    }
    Ok(Json::object()
        .set("ok", Json::Bool(true))
        .set("account_id", Json::str(account))
        .set("credential_revision", Json::int(revision))
        .set("venue", Json::str("binance"))
        .set("product", Json::str(product.as_str()))
        .set("symbol", Json::str(symbol))
        .set("fee_upper_bps", Json::int(bps)))
}

pub fn observe_account(account: &str, config: Option<&std::path::Path>) -> Result<Json> {
    let store = Store::local()?;
    let (binding, material, revision) = {
        let catalogue = store.read()?;
        let (binding, material, revision) = live_material(&catalogue, account)?;
        (binding.clone(), SecretJson(material.clone()), revision)
    };
    let scope = string(&binding, "account_scope")?;
    let timing = match config {
        Some(path) if string(&binding, "venue")? == "binance" =>
            binance_read_timing(path, account, &binding, Some(revision))?,
        _ => Default::default(),
    };
    match live_account_snapshot_with_timing(&binding, &material.0, timing) {
        Ok(snapshot) => {
            let identity = snapshot.get("identity").cloned().unwrap_or(Json::Null);
            let observed_at = observations::now_ns();
            let comparison = match observed_identity(&snapshot) {
                Some(value) if value == scope => "MATCH",
                Some(_) => "MISMATCH",
                None => "UNOBSERVED",
            };

            let saved = observations::record(&store.path, account, &identity, revision, comparison,
                                             Some(&snapshot), None)?;
            let mut receipt = Json::object();
            if let Some(reason) = saved.get("accounts").and_then(|rows| rows.get(account)).and_then(|row| row.get("last_error")) {
                receipt = receipt.set("last_error", reason.clone());
            }
            Ok(receipt
                .set("account_id", Json::str(account))
                .set("credential_revision", Json::int(revision))
                .set("venue", Json::str(string(&binding, "venue")?))
                .set("product", Json::str(string(&binding, "product")?))
                .set("identity_comparison", Json::str(comparison))
                .set("identity_update", Json::str("SKIPPED_READ_ONLY_REFRESH"))
                .set("observed_at_ns", Json::int(observed_at))
                .set("readings", snapshot))
        }
        Err(cause) => {
            observations::record(&store.path, account, &Json::object(), revision, "UNOBSERVED",
                                 None, Some(&cause.to_string()))?;
            Err(cause)
        }
    }
}

pub fn account_observations(account: Option<&str>) -> Result<Json> {
    let store = Store::local()?;
    observations::view(&store.path, account)
}

/// Trusted local receipt only. It may include private account identifiers and balances.
pub fn read_account(account: &str) -> Result<Json> {
    read_account_in(&Store::local()?, account, live_account_snapshot)
}

pub fn read_account_configured(account: &str, path: &std::path::Path) -> Result<Json> {
    read_account_in(&Store::local()?, account, |bind, material| {
        live_account_snapshot_with_timing(bind, material, binance_read_timing(path, account, bind, None)?)
    })
}

fn binance_read_timing(path: &std::path::Path, account: &str, bind: &Json, revision: Option<i64>)
    -> Result<crate::binance::NetworkTiming>
{
    let lane = crate::service::ServiceConfig::load(path)?;
    let reference = lane.live_credential_ref().ok_or_else(|| error("LIVE_BINANCE_CONFIG_REQUIRED"))?;
    if reference.id != account || revision.is_some_and(|value| reference.revision != value)
        || string(bind, "venue")? != "binance" || string(bind, "product")? != lane.product.as_str()
    {
        return Err(error("ACCOUNT_READ_SERVICE_CONFIG_MISMATCH"));
    }
    lane.binance.as_ref().map(|config| config.network_timing())
        .ok_or_else(|| error("LIVE_BINANCE_CONFIG_REQUIRED"))
}

fn read_account_in(store: &Store, account: &str, observe: impl FnOnce(&Json, &Json) -> Result<Json>) -> Result<Json> {
    if !id(account) {
        return Err(error("INVALID_CREDENTIAL_REFERENCE"));
    }
    let catalogue = store.read()?;
    let row = catalogue.rows()?.get(account).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    let binding = row.get("binding").ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
    if string(binding, "environment")? == "TESTNET" {
        return Err(error("TESTNET_UNSUPPORTED"));
    }
    if string(binding, "environment")? != "LIVE" || string(row, "state")? != CONFIGURED {
        return Err(error("CONFIGURED_LIVE_ACCOUNT_REQUIRED"));
    }
    let revision = revision(row, "revision")?;
    let material = slot_list(row)?.iter().find(|slot| slot.int_field("revision") == Ok(revision))
        .and_then(|slot| slot.get("material")).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    check_material(binding, material)?;
    let local_approval = view(account, row)?.bool_field("live_enabled")?;
    let binding = binding.clone();
    let material = SecretJson(material.clone());
    drop(catalogue);

    let snapshot = observe(&binding, &material.0)?;
    let configured = string(&binding, "account_scope")?;
    let comparison = match observed_identity(&snapshot) {
        Some(scope) if scope == configured => "MATCH",
        Some(_) => "MISMATCH",
        None => "UNOBSERVED",
    };
    let mut receipt = Json::object()
        .set("identity_update", Json::str("UNCHANGED"));
    let mut active_revision = revision;
    let mut active_scope = configured;
    let mut active_approval = local_approval;
    if let Some(scope) = observed_identity(&snapshot)
        .filter(|scope| *scope != configured && string(&binding, "venue") == Ok("binance")) {
        match refresh_scope(store, account, revision, &binding, &material.0, scope) {
            Ok(updated) => {
                active_revision = updated.int_field("revision")?;
                active_scope = scope;
                active_approval = false;
                receipt = receipt.set("identity_update", Json::str("UPDATED"))
                    .set("previous_identity", Json::str(configured));
            }
            Err(reason) => {
                receipt = receipt.set("identity_update", Json::str("RETAINED"))
                    .set("identity_update_reason", Json::str(reason.to_string()));
            }
        }
    }
    Ok(receipt
        .set("account_id", Json::str(account))
        .set("credential_revision", Json::int(active_revision))
        .set("venue", Json::str(string(&binding, "venue")?))
        .set("product", Json::str(string(&binding, "product")?))
        .set("configured_identity", Json::str(active_scope))
        .set("binding_comparison", Json::str(comparison))
        .set("local_live_sending_approval", Json::Bool(active_approval))
        .set("real_order_authorization", Json::str("NOT_EVALUATED"))
        .set("readings", snapshot))
}

fn refresh_scope(store: &Store, account: &str, expected: i64, bound: &Json, material: &Json, observed: &str) -> Result<Json> {
    let command_id = local_command_id()?;
    let request = SecretJson(bound.clone()
        .set("action", Json::str("put"))
        .set("command_id", Json::str(command_id))
        .set("account_id", Json::str(account))
        .set("expected_revision", Json::int(expected))
        .set("account_scope", Json::str(observed))
        .set("credentials", material.clone()));
    apply_local(store, &request.0, true, false)?.get("account").cloned()
        .ok_or_else(|| error("INVALID_CREDENTIAL_RECEIPT"))
}

fn local_command_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| error("LOCAL_RANDOM_UNAVAILABLE"))?;
    Ok(myrmeon_core::sha256::hex(&bytes))
}

fn apply(store: &Store, request: &Json) -> Result<Json> {
    apply_local(store, request, false, false)
}

fn signer_address(binding: &Json) -> Result<&str> {
    binding.get("signer_address").and_then(Json::as_str).map(Ok)
        .unwrap_or_else(|| string(binding, "account_scope"))
}

fn require_correctable(row: &Json) -> Result<()> {
    if string(row, "state")? != CONFIGURED
        || row.get("owner").and_then(Json::as_str).is_some()
        || row.get("live_origin").and_then(Json::as_str).is_some()
        || slot_list(row)?.iter().any(|slot| {
            slot.bool_field("used") == Ok(true)
                || slot.get("approved_lane_sha256").and_then(Json::as_str).is_some()
        })
    {
        return Err(error("ACCOUNT_BINDING_HAS_LIVE_RESPONSIBILITY"));
    }
    Ok(())
}

fn apply_local(store: &Store, request: &Json, refresh_scope: bool, verified: bool) -> Result<Json> {
    let action = string(request, "action")?;
    let account = string(request, "account_id")?;
    let command = string(request, "command_id")?;
    let expected = revision(request, "expected_revision")?;
    if !id(account) || !token(command, 128) {
        return Err(error("INVALID_CREDENTIAL_COMMAND_ID"));
    }
    let put = match action {
        "put" => {
            let mut required = vec!["action", "account_id", "command_id", "expected_revision", "venue",
                                    "product", "environment", "account_scope", "signature_type", "credentials"];
            if request.get("signer_address").is_some() { required.push("signer_address"); }
            fields(request, &required)?;
            if string(request, "environment")? == "TESTNET" {
                return Err(error("TESTNET_UNSUPPORTED"));
            }
            let bind = binding(request)?;
            let material = request
                .get("credentials")
                .ok_or_else(|| error("INVALID_CREDENTIAL_FIELDS"))?;
            check_material(&bind, material)?;
            Some((bind, material))
        }
        "revoke" | "delete" => {
            fields(
                request,
                &["action", "account_id", "command_id", "expected_revision"],
            )?;
            None
        }
        _ => return Err(error("UNKNOWN_CREDENTIAL_ACTION")),
    };
    let encoded = Zeroizing::new(request.canonical_bytes());
    let fingerprint = Digest::of(&encoded).hex();
    let _edit = store.edit_lock()?;
    let mut catalogue = store.read()?;
    let old = catalogue.rows()?.get(account);
    if let Some(old) = old.filter(|row| row.str_field("last_command_id") == Ok(command)) {
        if old.str_field("last_fingerprint") != Ok(fingerprint.as_str()) {
            return Err(error("CREDENTIAL_COMMAND_ID_CONFLICT"));
        }
        return acknowledge(account, command, old);
    }
    let current = old
        .map(|row| revision(row, "revision"))
        .transpose()?
        .unwrap_or(0);
    if current != expected {
        return Err(error("STALE_CREDENTIAL_REVISION"));
    }
    if old.is_none() && (put.is_none() || catalogue.rows()?.len() >= MAX_ACCOUNTS) {
        return Err(error("CREDENTIAL_ACCOUNT_UNAVAILABLE"));
    }
    let _account = store.account_lock(account)?;
    let next = current
        .checked_add(1)
        .ok_or_else(|| error("INVALID_CREDENTIAL_REVISION"))?;
    let mut slots = old
        .map(slot_list)
        .transpose()?
        .into_iter()
        .flatten()
        .filter(|slot| slot.bool_field("used") == Ok(true))
        .cloned()
        .collect::<Vec<_>>();
    let owner = old
        .and_then(|old| old.get("owner"))
        .cloned()
        .unwrap_or(Json::Null);
    let (bind, state) = match put {
        Some((bind, material)) => {
            if refresh_scope {
                let old = old.ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
                require_correctable(old)?;
                let previous = old.get("binding").ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
                let stored_material = slot_list(old)?.iter()
                    .find(|slot| slot.int_field("revision") == Ok(expected))
                    .and_then(|slot| slot.get("material"));
                let same_signer = if string(&bind, "venue")? == "polymarket" {
                    verified && string(previous, "venue")? == "polymarket"
                        && string(previous, "product")? == string(&bind, "product")?
                        && string(previous, "environment")? == "LIVE"
                        && (signer_address(previous)? == signer_address(&bind)?
                            || (previous.get("signer_address").is_none()
                                && string(previous, "signature_type")? == "EOA"
                                && string(previous, "account_scope")? == string(&bind, "account_scope")?))
                } else {
                    previous.clone().set("account_scope", Json::str(string(&bind, "account_scope")?)) == bind
                };
                if string(&bind, "environment")? != "LIVE" || previous == &bind || !same_signer
                    || stored_material != Some(material)
                {
                    return Err(error("INVALID_ACCOUNT_BINDING_CORRECTION"));
                }
            } else if let Some(previous) = old.and_then(|old| old.get("binding")) {
                let enrich_legacy_signer = verified && string(&bind, "venue")? == "polymarket"
                    && previous.get("signer_address").is_none()
                    && signer_address(&bind)? == string(previous, "account_scope")?
                    && previous.clone().set("signer_address", Json::str(signer_address(&bind)?)) == bind;
                if previous != &bind && !enrich_legacy_signer {
                    return Err(error("CREDENTIAL_ACCOUNT_BINDING_IMMUTABLE"));
                }
            }
            conflict(catalogue.rows()?, account, &bind, material)?;
            if material.as_object().is_some_and(|fields| {
                fields
                    .values()
                    .filter_map(Json::as_str)
                    .any(|secret| account == secret || command == secret)
            }) {
                return Err(error("CREDENTIAL_REUSED_AS_PUBLIC_IDENTIFIER"));
            }
            let mut slot = Json::object().set("revision", Json::int(next))
                .set("used", Json::Bool(false)).set("material", material.clone());
            if verified { slot = slot.set("last_verified_at_ns", Json::int(jsonutil::now_ns())); }
            slots.push(slot);
            (bind, CONFIGURED)
        }
        None => {
            let bind = old
                .and_then(|old| old.get("binding"))
                .cloned()
                .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
            let state = if action == "delete" {
                "DELETED"
            } else {
                "REVOKED"
            };
            (bind, state)
        }
    };
    let updated = Json::object()
        .set("binding", bind)
        .set("revision", Json::int(next))
        .set("state", Json::str(state))
        .set("live_origin", old.and_then(|row|row.get("live_origin")).cloned().unwrap_or(Json::Null))
        .set("native_client_frontier", old.and_then(|row| row.get("native_client_frontier")).cloned().unwrap_or(Json::Null))
        .set("owner", owner)
        .set("slots", Json::array(slots))
        .set("last_command_id", Json::str(command))
        .set("last_fingerprint", Json::str(fingerprint))
        .set("updated_at_ns", Json::int(jsonutil::now_ns()));
    let reply = acknowledge(account, command, &updated)?;
    if let Some(mut replaced) = catalogue.rows_mut()?.insert(account.into(), updated) {
        clear(&mut replaced);
    }
    store.save(&catalogue)?;
    Ok(reply)
}

// A read-only preflight. The service must still obtain the account and
// funding leases, check the opening, and recheck the slot before writing.
fn check_approval(store: &Store, lane: &crate::service::ServiceConfig) -> Result<()> {
    let reference = lane.live_credential_ref().ok_or_else(|| error("LIVE_CONFIG_REQUIRED"))?;
    let digest = lane.live_config_digest.ok_or_else(|| error("LIVE_CONFIG_REQUIRED"))?;
    let catalogue = store.read()?;
    let row = catalogue.rows()?.get(&lane.account).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
    let bind = jsonutil::object(row, "binding")?;
    let slot = slot_list(row)?.iter().find(|s| s.int_field("revision") == Ok(reference.revision))
        .ok_or_else(|| error("STALE_CREDENTIAL_REVISION"))?;
    if reference.id != lane.account || string(bind,"environment")? != "LIVE"
        || string(bind,"venue")? != lane.venue_name || string(bind,"product")? != lane.product.as_str()
        || slot.str_field("approved_lane_sha256") != Ok(digest.hex().as_str())
        || slot.int_field("last_verified_at_ns").is_err()
        || row.get("owner").is_some_and(|s| *s != Json::Null && s.as_str() != Some(&Reference::live_owner(lane).hex()))
        || (slot.bool_field("used") != Ok(true)
            && (revision(row,"revision")? != reference.revision || string(row,"state")? != CONFIGURED))
    {
        return Err(error("LIVE_LANE_NOT_AUTHORIZED"));
    }
    Ok(())
}

pub(crate) fn check_live_approval(lane: &crate::service::ServiceConfig) -> Result<()> {
    check_approval(&Store::local()?, lane)
}

fn inspect_live(config: &crate::service::ServiceConfig, original: &Json) -> Result<Json> {
    let digest = config.live_config_digest.ok_or_else(||error("LIVE_CONFIG_REQUIRED"))?;
    if digest != Digest::of_json(original) {
        return Err(error("LIVE_SERVICE_CONFIGURATION_CHANGED"));
    }
    let source = if config.has_manual_book() { Json::str("desk-tickets") } else { Json::Null };
    Ok(Json::object().set("mode",Json::str("LIVE")).set("endpoint",Json::str(&config.venue_addr))
        .set("account_id",Json::str(&config.account)).set("lane_sha256",Json::str(digest.hex()))
        .set("product",Json::str(config.product.as_str())).set("instrument",Json::str(&config.instrument))
        .set("funding_source", source)
        .set("manual_operator", config.manual_operator().map(Json::str).unwrap_or(Json::Null))
        .set("required_components", Json::array(config.required_components().into_iter().map(Json::str).collect()))
        .set("capital_cap",Json::str(config.capital.cap.to_canonical())).set("quote",Json::str(&config.quote))
        .set("max_order_notional",Json::str(config.limits.max_order_notional.to_canonical()))
        .set("strategy_grants", config.live_grant_details()))
}

/// The trusted local executable accepts mutation payloads over stdin. Its return
/// values can be rendered directly. This command is not part of IPC or MCP.
pub fn operator_command(action: &str, stdin: impl Read) -> Result<Json> {
    let store = Store::local()?;
    match action {
        "status" => status(&store),
        "apply" | "verify" | "authorize-live" | "inspect-live" | "inspect-binding" => {
            let mut bytes = Zeroizing::new(Vec::new());
            stdin
                .take(MAX_COMMAND + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| error("CREDENTIAL_STDIN_UNREADABLE"))?;
            if bytes.len() as u64 > MAX_COMMAND {
                return Err(error("CREDENTIAL_COMMAND_TOO_LARGE"));
            }
            let request = parse(&bytes)?;
            if action == "inspect-binding" || request.0.get("replace_unused").is_some() {
                return Err(error("REINITIALIZE_REQUIRED"));
            }
            let doc_for_grant = if matches!(action, "inspect-live" | "authorize-live") {
                let path = std::path::Path::new(string(&request.0,"service_config")?);
                let doc = jsonutil::load(path)?;
                #[cfg(feature="interval")]
                if doc.get("series_authority").is_some() {
                    crate::service::ServiceConfig::require_current_opening(&doc)?;
                    let summary = crate::interval_rollover::authority::inspect(&doc)
                        .map_err(|e| EconError::InvalidInput(e.to_string()))?;
                    if summary.str_field("mode")? != "LIVE" { return Err(error("LIVE_CONFIG_REQUIRED")); }
                    if action=="inspect-live" {
                        fields(&request.0,&["service_config"])?;
                        return Ok(summary);
                    }
                    // A single-contract confirmation cannot approve a family.
                    fields(&request.0,&["account_id","expected_revision","service_config","confirm_series_sha256"])?;
                    let account=string(&request.0,"account_id")?;
                    let expected=revision(&request.0,"expected_revision")?;
                    let reference=Reference::parse(doc.get("venue").ok_or_else(||error("LIVE_CONFIG_REQUIRED"))?)?
                        .ok_or_else(||error("LIVE_CONFIG_REQUIRED"))?;
                    if reference.id!=account || summary.str_field("account_id")?!=account || reference.revision!=expected
                        || summary.str_field("lane_sha256")?!=string(&request.0,"confirm_series_sha256")?
                        || jsonutil::now_ns()>=summary.int_field("expires_at_ns")? {
                        return Err(error("SERIES_SCOPE_CONFIRMATION_REQUIRED"));
                    }
                    return authorize_revision(&store,account,expected,"polymarket",Product::PredictionClaim,Digest::of_json(&doc));
                }
                doc
            } else { Json::Null };
            if action == "inspect-live" {
                fields(&request.0, &["service_config"])?;
                let config = crate::service::ServiceConfig::load(std::path::Path::new(string(&request.0,"service_config")?))?;
                inspect_live(&config, &doc_for_grant)
            } else if action == "verify" {
                verify_live(&store, &request.0, |bind, material| {
                    let timing = match request.0.get("service_config") {
                        Some(_) => binance_read_timing(
                            std::path::Path::new(string(&request.0, "service_config")?),
                            string(&request.0, "account_id")?, bind, Some(revision(&request.0, "expected_revision")?),
                        )?,
                        None => Default::default(),
                    };
                    observe_live_account(bind, material, timing)
                })
            }
            else if action == "authorize-live" {
                if request.0.get("initial_or_same").is_some() {
                    fields(&request.0, &["account_id", "expected_revision", "service_config", "initial_or_same"])?;
                } else {
                    fields(&request.0, &["account_id", "expected_revision", "service_config"])?;
                }
                let path = std::path::Path::new(string(&request.0,"service_config")?);
                let lane = crate::service::ServiceConfig::load(path)?;
                let digest = lane.live_config_digest.ok_or_else(|| error("LIVE_CONFIG_REQUIRED"))?;
                if digest != Digest::of_json(&doc_for_grant) {
                    return Err(error("LIVE_SERVICE_CONFIGURATION_CHANGED"));
                }
                let reference = lane.live_credential_ref().ok_or_else(||error("LIVE_CONFIG_REQUIRED"))?;
                if reference.id != string(&request.0,"account_id")? || reference.revision != revision(&request.0,"expected_revision")? {
                    return Err(error("LIVE_SERVICE_CREDENTIAL_REVISION_MISMATCH"));
                }
                authorize_live(&store, &request.0, &lane)
            } else { apply(&store, &request.0) }
        }
        _ => Err(error("UNKNOWN_CREDENTIAL_COMMAND")),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Reference {
    id: String,
    revision: i64,
}

impl Reference {
    pub(crate) fn revision(&self) -> i64 {
        self.revision
    }

    pub(crate) fn parse(venue: &Json) -> Result<Option<Self>> {
        match (
            venue.get("credential_ref"),
            venue.get("credential_revision"),
        ) {
            (None, None) => Ok(None),
            (Some(Json::Str(account)), Some(Json::Int(revision)))
                if id(account) && *revision > 0 =>
            {
                Ok(Some(Self {
                    id: account.clone(),
                    revision: *revision,
                }))
            }
            _ => Err(error("INVALID_CREDENTIAL_REFERENCE")),
        }
    }

    fn live_owner(lane: &crate::service::ServiceConfig) -> Digest {
        // This is a recovery owner within an immutable verified account
        // binding. The account does not belong to its first symbol.
        if lane.has_manual_book() {
            return Digest::of_json(&Json::array(vec![
                Json::str("private-operator"),
                Json::str(&lane.venue_name),
                Json::str(lane.product.as_str()),
                Json::str(&lane.domain_id),
                Json::str(&lane.risk_domain),
                Json::str(&lane.logical_run),
            ]));
        }
        Digest::of_json(&Json::array(vec![
            Json::str(&lane.domain_id),
            Json::str(&lane.risk_domain),
            Json::str(&lane.logical_run),
            Json::str(lane.scope.as_str()),
        ]))
    }

    pub(crate) fn load(&self, lane: &crate::service::ServiceConfig) -> Result<Lease> {
        if self.id != lane.account {
            return Err(error("CREDENTIAL_ACCOUNT_MISMATCH"));
        }
        let owner = Self::live_owner(lane).hex();
        self.load_in(&Store::local()?, &lane.venue_name, lane.product, owner, lane.live_config_digest)
    }

    #[cfg(test)]
    fn load_bound(&self, store: &Store, venue: &str, product: Product, owner: String) -> Result<Lease> {
        self.load_in(store, venue, product, owner, None)
    }

    fn load_in(
        &self,
        store: &Store,
        venue: &str,
        product: Product,
        owner: String,
        live_config: Option<Digest>,
    ) -> Result<Lease> {
        let _edit = store.edit_lock()?;
        let lock = store.account_lock(&self.id)?;
        let catalogue = store.read()?;
        let account = catalogue
            .rows()?
            .get(&self.id)
            .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
        let bind = account
            .get("binding")
            .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
        if string(bind, "environment")? != if live_config.is_some() { "LIVE" } else { CONTROLLED } {
            return Err(error("PRIVATE_VENUE_REQUEST_NOT_AUTHORIZED"));
        }
        if string(bind, "venue")? != venue || string(bind, "product")? != product.as_str() {
            return Err(error("CREDENTIAL_PRODUCT_MISMATCH"));
        }
        if let Some(Json::Str(original)) = account.get("owner") {
            if original != &owner {
                return Err(error("CREDENTIAL_ACCOUNT_DIFFERENT_RECOVERY_OWNER"));
            }
        }
        let can_write = revision(account, "revision")? == self.revision
            && string(account, "state")? == CONFIGURED;
        let slot = slot_list(account)?
            .iter()
            .find(|slot| slot.int_field("revision") == Ok(self.revision))
            .ok_or_else(|| error("CREDENTIAL_RECONCILIATION_MATERIAL_UNAVAILABLE"))?;
        // "used" permits reconciliation of the original lane on a revoked
        // revision. It never admits a rewritten document with the same owner.
        if live_config.is_some_and(|hash| slot.str_field("approved_lane_sha256") != Ok(hash.hex().as_str())) {
            return Err(error("LIVE_LANE_NOT_AUTHORIZED"));
        }
        if live_config.is_some() && !can_write && slot.bool_field("used") != Ok(true) { return Err(error("LIVE_LANE_NOT_AUTHORIZED")); }
        if !can_write && slot.bool_field("used") != Ok(true) {
            return Err(error("CREDENTIAL_REVISION_REVOKED"));
        }
        let material = slot
            .get("material")
            .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
        check_material(bind, material)?;
        Ok(Lease {
            has_native_frontier: account.get("native_client_frontier").is_some_and(|v| v != &Json::Null),
            _lock: lock,
            _funds_lock: store.funds_lock(bind)?,
            store: Store {
                path: store.path.clone(),
            },
            reference: self.clone(),
            owner,
            scope: Zeroizing::new(string(bind, "account_scope")?.into()),
            material: SecretJson(material.clone()),
            #[cfg(feature = "polymarket-native")]
            wallet: if venue == "polymarket" { Some(crate::polymarket::wallet::Wallet::configured(bind)?) } else { None },
            can_write,
        })
    }
}

pub(crate) struct Lease {
    pub(crate) has_native_frontier: bool,
    _lock: File,
    _funds_lock: File,
    store: Store,
    reference: Reference,
    owner: String,
    scope: Zeroizing<String>,
    material: SecretJson,
    #[cfg(feature = "polymarket-native")]
    pub(crate) wallet: Option<crate::polymarket::wallet::Wallet>,
    pub(crate) can_write: bool,
}

impl Lease {
    pub(crate) fn clear_material(&mut self) {
        clear(&mut self.material.0);
    }

    pub(crate) fn secret(&self, field: &str) -> Result<&str> {
        string(&self.material.0, field)
    }

    pub(crate) fn require_scope(&self, observed: &str) -> Result<()> {
        if self.scope.as_str() != observed {
            return Err(error("NATIVE_VENUE_ACCOUNT_SCOPE_MISMATCH"));
        }
        Ok(())
    }

    /// Compare-and-advance the range evidence while the existing account
    /// and funds leases are held. A retry may only repeat the same event.
    /// No per-order write, credential material or global trading lock.
    pub(crate) fn check_client_frontier(&self, expected: Option<&Json>, next: Option<&Json>) -> Result<()> {
        let reject = || error("NATIVE_CLIENT_FRONTIER_UNVERIFIED");
        let _edit = self.store.edit_lock()?;
        let mut catalogue = self.store.read()?;
        let row = catalogue.rows_mut()?.get_mut(&self.reference.id).ok_or_else(reject)?;
        if !self.can_write || row.str_field("owner")? != self.owner
            || row.int_field("revision")? != self.reference.revision || row.str_field("state")? != CONFIGURED
        { return Err(reject()); }
        let actual = row.get("native_client_frontier").filter(|v| **v != Json::Null);
        if actual == next { return Ok(()); }
        if actual != expected { return Err(reject()); }
        let value = next.ok_or_else(reject)?;
        if let Some(old) = actual {
            if value.int_field("end_exclusive")? <= old.int_field("end_exclusive")?
                || old.get("opening") != value.get("opening") || old.get("seed") != value.get("seed")
            { return Err(reject()); }
        }
        object(row)?.insert("native_client_frontier".into(), value.clone());
        self.store.save(&catalogue)
    }

    pub(crate) fn bind_live_origin(&self, fresh: bool, opening: Digest) -> Result<()> {
        let _edit = self.store.edit_lock()?;
        let mut catalogue = self.store.read()?;
        let row = catalogue.rows_mut()?.get_mut(&self.reference.id).ok_or_else(||error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?;
        match (row.get("live_origin").and_then(Json::as_str), fresh) {
            (None, true) if self.can_write => {
                object(row)?.insert("live_origin".into(), Json::str(opening.hex()));
                self.store.save(&catalogue)
            }
            (Some(existing), false) if existing == opening.hex() => Ok(()),
            _ => Err(error("LIVE_ACCOUNT_OPENING_HISTORY_MISMATCH")),
        }
    }

    pub(crate) fn confirm(&self, observed: &str) -> Result<()> {
        self.require_scope(observed)?;
        let _edit = self.store.edit_lock()?;
        let mut catalogue = self.store.read()?;
        let row = object(
            catalogue
                .rows_mut()?
                .get_mut(&self.reference.id)
                .ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?,
        )?;
        row.insert("owner".into(), Json::str(&self.owner));
        let Some(Json::Array(slots)) = row.get_mut("slots") else {
            return Err(error("INVALID_CREDENTIAL_CATALOGUE"));
        };
        let slot = slots
            .iter_mut()
            .find(|slot| slot.int_field("revision") == Ok(self.reference.revision))
            .ok_or_else(|| error("CREDENTIAL_RECONCILIATION_MATERIAL_UNAVAILABLE"))?;
        let slot = object(slot)?;
        slot.insert("used".into(), Json::Bool(true));
        slot.insert("last_verified_at_ns".into(), Json::int(jsonutil::now_ns()));
        self.store.save(&catalogue)
    }
}
