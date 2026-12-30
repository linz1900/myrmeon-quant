//! Native authenticated HTTP applied at Gateway's existing socket-write fence.
use super::{invalid, signing::{eoa_address, l1_signature, l2_signature, SignedOrder},
    wallet::{parse_address, public_agent, Kind, Polygon, Wallet}};
use crate::gateway::FirstWrite;
use myrmeon_core::json::Json;
use crate::native_http::{Http, Pending, Session};
use k256::ecdsa::SigningKey;
use rustls::{pki_types::CertificateDer, ClientConfig, RootCertStore};
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::Duration;
use ureq_proto::http::Method;
use zeroize::Zeroizing;

pub(crate) struct Clob {
    http: Http,
    read_connected: Option<Arc<AtomicBool>>,
    address: String,
    owner: Zeroizing<String>,
    secret: Zeroizing<Vec<u8>>,
    /// The exact API secret text from the credential lease. The user-channel
    /// subscription frame takes the original text, not the decoded HMAC key.
    user_secret: super::private_stream::SubscriptionSecret,
    passphrase: Zeroizing<String>,
}

pub(crate) fn live_key(private: &str) -> myrmeon_core::error::Result<SigningKey> {
    let bytes = Zeroizing::new(alloy_primitives::hex::decode(private.strip_prefix("0x").unwrap_or(private))
        .map_err(|_| super::invalid("invalid EOA key"))?);
    let key = SigningKey::from_slice(&bytes).map_err(|_| super::invalid("invalid EOA key"))?;
    Ok(key)
}

pub(super) fn live_secret(encoded: &str) -> myrmeon_core::error::Result<Zeroizing<Vec<u8>>> {
    use base64::{engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD}, Engine};
    let secret = Zeroizing::new(URL_SAFE.decode(encoded).or_else(|_| URL_SAFE_NO_PAD.decode(encoded))
        .map_err(|_| super::invalid("invalid CLOB API secret encoding"))?);
    if secret.is_empty() { return Err(super::invalid("empty CLOB API secret")); }
    Ok(secret)
}

fn live_reader(material: &Json, address: String, read_connected: Option<Arc<AtomicBool>>) -> myrmeon_core::error::Result<Clob> {
    let secret = live_secret(material.str_field("api_secret")?)?;
    let http = Http::account_read(crate::native_http::ProductionVenue::Polymarket, Duration::from_secs(5))
        .map_err(|_| super::invalid("cannot initialize account TLS"))?;
    Ok(Clob { http, read_connected, address, owner: Zeroizing::new(material.str_field("api_key")?.to_owned()),
        secret, user_secret: super::private_stream::SubscriptionSecret::ReadOnly,
        passphrase: Zeroizing::new(material.str_field("passphrase")?.to_owned()) })
}

fn account_time() -> myrmeon_core::error::Result<u64> {
    u64::try_from(crate::jsonutil::now_ns() / 1_000_000_000)
        .map_err(|_| super::invalid("clock before Unix epoch"))
}

pub(crate) fn identify_live_wallet(material: &Json, hint: Option<&str>) -> myrmeon_core::error::Result<Wallet> {
    let key = live_key(material.str_field("private_key")?)?;
    let signer = eoa_address(&key);
    let agent = public_agent(Duration::from_secs(5))?;
    let rpc_url = Polygon::default_url();
    let polygon = Polygon::production(&agent, &rpc_url);
    let wallet = match hint {
        Some(address) => Wallet::bind(signer, parse_address(address)?)?,
        None => {
            let profile = crate::native_http::public_document(
                &agent, &format!("https://gamma-api.polymarket.com/public-profile?address={signer:#x}"),
            ).ok();
            match profile.as_ref().and_then(|profile| profile.get("proxyWallet")).and_then(Json::as_str) {
                Some(address) => Wallet::bind(signer, parse_address(address)?)?,
                None => polygon.as_ref().map_err(|error| invalid(&error.to_string()))?.discover(signer)?,
            }
        }
    };
    let clob = live_reader(material, format!("{signer:#x}"), None)?;
    verify_wallet(wallet, &key, &clob, polygon.as_ref().ok())?;
    Ok(wallet)
}

pub(crate) fn verify_live_identity(binding: &Json, material: &Json) -> myrmeon_core::error::Result<String> {
    let wallet = Wallet::configured(binding)?;
    let key = live_key(material.str_field("private_key")?)?;
    let clob = live_reader(material, format!("{:#x}", wallet.signer), None)?;
    let agent = public_agent(Duration::from_secs(5))?;
    let rpc_url = Polygon::default_url();
    let polygon = Polygon::production(&agent, &rpc_url);
    verify_wallet(wallet, &key, &clob, polygon.as_ref().ok())?;
    Ok(format!("{:#x}", wallet.funder))
}

pub(super) fn verify_wallet(wallet: Wallet, key: &SigningKey, clob: &Clob, polygon: Option<&Polygon<'_>>) -> myrmeon_core::error::Result<()> {
    if eoa_address(key) != wallet.signer { return Err(invalid("POLYMARKET_SIGNER_KEY_MISMATCH")); }
    let funding_proof = if wallet.kind == Kind::Eoa { None } else {
        let polygon = polygon.ok_or_else(|| invalid("POLYGON_READ_RPC_UNAVAILABLE"))?;
        polygon.verify(wallet)?;
        Some(polygon)
    };
    let now = account_time()?;
    clob.verify_l2_api_key(now).map_err(|reason| invalid(reason))?;
    let balance = clob.collateral_balance(wallet, now).map_err(|_| invalid("CLOB_COLLATERAL_BALANCE_UNAVAILABLE"))?;
    if let Some(polygon) = funding_proof {
        if polygon.collateral(wallet)?.to_string() != balance {
            return Err(invalid("CLOB_COLLATERAL_DIFFERS_FROM_FUNDING_WALLET"));
        }
    }
    Ok(())
}

pub(crate) fn read_live_account(binding: &Json, material: &Json) -> myrmeon_core::error::Result<Json> {
    let wallet = Wallet::configured(binding)?;
    let key = live_key(material.str_field("private_key")?)?;
    let connected = Arc::new(AtomicBool::new(false));
    let clob = live_reader(material, format!("{:#x}", wallet.signer), Some(connected.clone()));
    let agent = public_agent(Duration::from_secs(5));
    let rpc_url = Polygon::default_url();
    let polygon = agent.as_ref().ok().and_then(|agent| Polygon::production(agent, &rpc_url).ok());
    let mut result = account_read(wallet, &key, clob.as_ref().ok(), polygon.as_ref(), |url| {
        let agent = agent.as_ref().map_err(|_| io::Error::other("public exchange transport unavailable"))?;
        crate::native_http::public_document(agent, url)
    })?;
    use crate::credentials::{read_observed, read_unavailable};
    result = result.set("network", if connected.load(Ordering::Relaxed) { read_observed(Json::str("CLOB_TLS_ESTABLISHED")) }
        else { read_unavailable("CLOB_TLS_NOT_ESTABLISHED") });
    Ok(result)
}

pub(crate) fn account_read(
    wallet: Wallet, key: &SigningKey, clob: Option<&Clob>, polygon: Option<&Polygon<'_>>,
    positions_get: impl Fn(&str) -> io::Result<Json>,
) -> myrmeon_core::error::Result<Json> {
    use crate::credentials::{read_observed, read_unavailable};
    let local_signer = eoa_address(key);
    let authority = if local_signer != wallet.signer {
        read_unavailable("POLYMARKET_SIGNER_KEY_MISMATCH")
    } else if wallet.kind == Kind::Eoa || polygon.is_some_and(|polygon| polygon.verify(wallet).is_ok()) {
        read_observed(wallet.to_json())
    } else {
        read_unavailable("POLYMARKET_WALLET_AUTHORITY_UNVERIFIED")
    };
    let polygon_balance = polygon.and_then(|polygon| {
        polygon.check_chain().and_then(|_| polygon.collateral(wallet)).ok().map(|amount| amount.to_string())
    });
    let now = account_time()?;
    let clob = clob.filter(|_| local_signer == wallet.signer);
    let authentication = clob.ok_or("CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED")
        .and_then(|client| client.verify_l2_api_key(now));
    let authenticated = authentication.is_ok();
    let balance = clob.filter(|_| authenticated).and_then(|clob| clob.collateral_balance(wallet, now).ok());
    let collateral = match balance {
        Some(balance) if wallet.kind == Kind::Eoa || polygon_balance.as_ref() == Some(&balance) =>
            read_observed(Json::object().set("collateral_base_units", Json::str(balance))
                .set("funding_wallet", Json::str(format!("{:#x}", wallet.funder))).set("decimals", Json::int(6))),
        Some(balance) => read_unavailable(if polygon_balance.is_some() { "CLOB_COLLATERAL_DIFFERS_FROM_FUNDING_WALLET" }
                                        else { "CLOB_FUNDING_WALLET_BALANCE_UNCORROBORATED" })
            .set("clob_reported_base_units", Json::str(balance)),
        None => read_unavailable("CLOB_COLLATERAL_BALANCE_UNAVAILABLE"),
    };
    let identity = if authenticated && authority.str_field("status") == Ok("OBSERVED") {
        read_observed(Json::str(format!("{:#x}", wallet.funder)))
    } else {
        read_unavailable("CLOB_SIGNER_OR_FUNDING_WALLET_UNVERIFIED")
    };
    Ok(Json::object()
        .set("identity", identity)
        .set("account_type", read_observed(Json::str(wallet.kind.name())))
        .set("locally_derived_eoa", read_observed(Json::str(format!("{local_signer:#x}"))))
        .set("wallet_authority", authority)
        .set("funding_wallet", read_observed(Json::str(format!("{:#x}", wallet.funder))))
        .set("private_authentication", if authenticated { read_observed(Json::str("CLOB_SIGNER_API_KEY_VERIFIED")) }
            else { read_unavailable(authentication.unwrap_err()) })
        .set("balances", collateral)
        .set("polygon_collateral", polygon_balance.map_or_else(|| read_unavailable("POLYGON_FUNDING_WALLET_BALANCE_UNAVAILABLE"),
            |amount| read_observed(Json::object().set("collateral_base_units", Json::str(amount)).set("decimals", Json::int(6)))))
        .set("open_orders", match clob.filter(|_| authenticated) {
            None => read_unavailable("CLOB_OPEN_ORDERS_UNAVAILABLE"),
            Some(clob) => match clob.open_orders(now) {
                Ok(rows) => read_observed(Json::array(rows)).set("coverage", Json::str("COMPLETE_OPEN_ORDERS")),
                Err(cause) => read_unavailable(&format!("CLOB_OPEN_ORDERS_UNAVAILABLE: {cause}")),
            },
        })
        .set("positions", public_positions(wallet, positions_get)))
}

fn public_positions(wallet: Wallet, get: impl Fn(&str) -> io::Result<Json>) -> Json {
    use crate::credentials::{read_observed, read_unavailable};
    let mut rows = Vec::new();
    let mut cursors = std::collections::BTreeSet::new();
    let mut url = format!("https://data-api.polymarket.com/v2/positions?user={:#x}&status=OPEN&filter_type=TOKENS&filter_amount=0&limit=100", wallet.funder);
    let base = url.clone();
    let mut reason = "POLYMARKET_POSITIONS_PAGE_LIMIT";
    for _ in 0..8 {
        let Ok(page) = get(&url) else { reason = "PUBLIC_POLYMARKET_POSITIONS_UNAVAILABLE"; break; };
        let Some(items) = page.get("data").and_then(Json::as_array) else {
            reason = "PUBLIC_POLYMARKET_POSITIONS_INVALID"; break;
        };
        if items.len() > 100 || items.iter().any(|item| item.str_field("proxy_wallet").ok()
                        .and_then(|address| parse_address(address).ok()) != Some(wallet.funder)) {
            reason = "PUBLIC_POLYMARKET_POSITION_WALLET_MISMATCH"; break;
        }
        rows.extend(items.iter().cloned());
        match page.get("pagination").and_then(|p| p.get("next_cursor")) {
            Some(Json::Null) => return read_observed(Json::array(rows)).set("coverage", Json::str("COMPLETE_OPEN_POSITIONS")),
            Some(Json::Str(cursor)) if !cursor.is_empty() && cursor.len() <= 1024 && cursors.insert(cursor.clone()) => {
                let cursor = percent_encoding::utf8_percent_encode(cursor, percent_encoding::NON_ALPHANUMERIC);
                url = format!("{base}&cursor={cursor}");
            }
            _ => { reason = "PUBLIC_POLYMARKET_POSITIONS_CURSOR_INVALID"; break; }
        }
    }
    if rows.is_empty() { read_unavailable(reason) } else {
        Json::object().set("status", Json::str("PARTIAL")).set("reason", Json::str(reason)).set("data", Json::array(rows))
    }
}

impl Clob {
    pub(super) fn overlap_order_handshake(&self) { self.http.overlap_order_handshake(); }
    fn connect(&self, path: &str) -> io::Result<Session> {
        let session = if path.starts_with("/auth/") { self.http.connect()? } else { self.http.connect_read()? };
        if let Some(observation) = &self.read_connected {
            observation.store(true, Ordering::Relaxed);
        }
        Ok(session)
    }

    pub(super) fn official(address: String, owner: String, secret: Zeroizing<Vec<u8>>, user_secret: String, passphrase: String, timeout: Duration) -> io::Result<Self> {
        Ok(Self { http: Http::production(crate::native_http::ProductionVenue::Polymarket, timeout)?, read_connected: None, address,
            owner: Zeroizing::new(owner), secret, user_secret: super::private_stream::SubscriptionSecret::Official(Zeroizing::new(user_secret)),
            passphrase: Zeroizing::new(passphrase) })
    }

    pub(crate) fn controlled(
        endpoint: SocketAddr,
        certificate: Vec<u8>,
        signer_address: String,
        api_owner: String,
        secret: Vec<u8>,
        passphrase: String,
        timeout: Duration,
    ) -> io::Result<Self> {
        if !endpoint.ip().is_loopback() || endpoint.port() == 0 || timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "controlled Polymarket endpoint and timeout required",
            ));
        }
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(certificate))
            .map_err(io::Error::other)?;
        let mut tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(io::Error::other)?
                .with_root_certificates(roots)
                .with_no_client_auth();
        tls.enable_early_data = false;
        tls.resumption = rustls::client::Resumption::disabled();
        let http = Http {
            standby: Default::default(), read_slot: Default::default(), write_slot: Default::default(),
            target: crate::native_http::Target::Controlled(endpoint),
            tls: Arc::new(tls),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
            timeout,
        };
        Ok(Self {
            http,
            read_connected: None,
            address: signer_address,
            owner: Zeroizing::new(api_owner),
            secret: Zeroizing::new(secret),
            user_secret: super::private_stream::SubscriptionSecret::Controlled,
            passphrase: Zeroizing::new(passphrase),
        })
    }

    /// Current API: caller supplies the account wallet and signer key; the L2
    /// key/secret/passphrase are derived from an L1 signature instead of being
    /// copied from Polymarket settings. Returns the credentials to store.
    pub(crate) fn derive_credentials(
        signer: &SigningKey,
        address: &str,
        timeout: Duration,
    ) -> io::Result<(String, String, String)> {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let signature = Zeroizing::new(l1_signature(signer, time).map_err(io::Error::other)?);
        let when = time.to_string();
        let http = Http::production(crate::native_http::ProductionVenue::Polymarket, timeout)?;
        let mut response = http.send_application(
            http.connect()?, Method::GET, "/auth/derive-api-key", &[
                ("POLY_ADDRESS", address),
                ("POLY_SIGNATURE", signature.as_str()),
                ("POLY_TIMESTAMP", when.as_str()),
                ("POLY_NONCE", "0"),
            ], &[], None,
        )?.read()?;
        let parsed = if response.status == 200 {
            let key = response.body.str_field("apiKey").map(str::to_owned);
            let secret = response.body.str_field("secret").map(str::to_owned);
            let passphrase = response.body.str_field("passphrase").map(str::to_owned);
            match (key, secret, passphrase) {
                (Ok(key), Ok(secret), Ok(passphrase)) => Ok((key, secret, passphrase)),
                _ => Err(io::Error::other("CLOB credential derivation returned incomplete fields")),
            }
        } else {
            Err(io::Error::other("CLOB credential derivation failed"))
        };
        crate::credentials::clear(&mut response.body);
        parsed
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    /// The raw authenticated `user` subscription frame. The caller owns the
    /// returned secret-bearing string and must never log or persist it. Only
    /// the private stream client's first WebSocket text frame consumes it.
    pub(crate) fn user_subscription(&self, live: bool) -> io::Result<Zeroizing<String>> {
        // Keep the controlled HMAC key opaque until H1 is explicitly enabled.
        let secret = self.user_secret.for_mode(live, self.secret.as_slice())?;
        if secret.is_empty() || self.owner.is_empty() || self.passphrase.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty H1 credentials"));
        }
        Ok(Zeroizing::new(
            Json::object()
                .set(
                    "auth",
                    Json::object()
                        .set("apiKey", Json::str(self.owner.as_str()))
                        .set("secret", Json::str(secret))
                        .set("passphrase", Json::str(self.passphrase.as_str())),
                )
                .set("type", Json::str("user"))
                .canonical_string(),
        ))
    }

    pub(crate) fn verify_eoa(&self, key: &SigningKey, time: u64) -> io::Result<()> {
        self.verify_api_key(key, time)?;
        let signer = self.address.parse().map_err(io::Error::other)?;
        self.collateral_balance(Wallet::eoa(signer), time)?;
        Ok(())
    }

    fn verify_api_key(&self, key: &SigningKey, time: u64) -> io::Result<()> {
        let signature = Zeroizing::new(l1_signature(key, time).map_err(io::Error::other)?);
        let when = time.to_string();
        let mut response = self.http.send_application(
            self.connect("/auth/derive-api-key")?, Method::GET, "/auth/derive-api-key", &[
                ("POLY_ADDRESS", self.address.as_str()),
                ("POLY_SIGNATURE", signature.as_str()),
                ("POLY_TIMESTAMP", when.as_str()),
                ("POLY_NONCE", "0"),
            ], &[], None,
        )?.read()?;
        let matches = response.status == 200 && response.body.str_field("apiKey") == Ok(self.owner());
        crate::credentials::clear(&mut response.body);
        if !matches {
            return Err(io::Error::other("CLOB wallet and API key binding unverified"));
        }
        Ok(())
    }

    fn verify_l2_api_key(&self, time: u64) -> Result<(), &'static str> {
        let mut response = self.get("/auth/api-keys", time)
            .map_err(|_| "CLOB_AUTH_RESPONSE_UNAVAILABLE")?;
        let result = match response.status {
            200 => match response.body.get("apiKeys").and_then(Json::as_array) {
                Some(keys) if keys.iter().any(|key| key.as_str() == Some(self.owner())) => Ok(()),
                Some(keys) if keys.iter().all(|key| key.as_str().is_some()) => Err("CLOB_SIGNER_KEY_NOT_LISTED"),
                _ => Err("CLOB_AUTH_RESPONSE_UNAVAILABLE"),
            },
            401 => Err("CLOB_AUTH_REJECTED"),
            403 | 451 => Err("CLOB_AUTH_ACCESS_DENIED"),
            429 => Err("CLOB_AUTH_RATE_LIMITED"),
            _ => Err("CLOB_AUTH_RESPONSE_UNAVAILABLE"),
        };
        crate::credentials::clear(&mut response.body);
        result
    }

    /// Live orders on the deposit wallet, used only to report locked collateral.
    /// Wallet-wide endpoint: it includes orders placed by any session signer.
    pub(crate) fn open_orders(&self, time: u64) -> io::Result<Vec<Json>> {
        self.open_orders_gated(time, || true, |_| {})
    }

    /// Same wallet-wide paginator, with an account-scoped gate checked before
    /// every page GET. A 429 on any page reports its `Retry-After` through
    /// `on_limit` and fails the entire read: rows from earlier pages are never
    /// returned as a complete page set. The original non-200 cleanup, cursor
    /// validation and total-row bound below are kept unchanged.
    pub(crate) fn open_orders_gated(
        &self,
        time: u64,
        mut allowed: impl FnMut() -> bool,
        mut on_limit: impl FnMut(Option<std::time::Duration>),
    ) -> io::Result<Vec<Json>> {
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = std::collections::BTreeSet::new();
        for _ in 0..8 {
            let path = match &cursor {
                None => "/data/wallet-open-orders".to_owned(),
                Some(value) => format!("/data/wallet-open-orders?cursor={}",
                    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC)),
            };
            if !allowed() {
                return Err(io::Error::other("CLOB wallet open orders blocked by account rate-limit backoff"));
            }
            let mut response = self.get(&path, time)?;
            if response.status == 429 {
                on_limit(response.retry_after);
            }
            if response.status != 200 {
                let status = response.status;
                let detail = response.body.get("error").and_then(Json::as_str)
                    .or_else(|| response.body.get("code").and_then(Json::as_str))
                    .unwrap_or("no error field").to_owned();
                crate::credentials::clear(&mut response.body);
                return Err(io::Error::other(format!("CLOB wallet open orders HTTP {status}: {detail}")));
            }
            let page = response.body.get("data").and_then(Json::as_array).cloned()
                .ok_or_else(|| io::Error::other("CLOB wallet open orders reply has no data"))?;
            rows.extend(page);
            if rows.len() > 2000 {
                crate::credentials::clear(&mut response.body);
                return Err(io::Error::other("CLOB returned too many open orders"));
            }
            // Only an explicit string can attest the end of a wallet page.
            let next = response.body.get("next_cursor").and_then(Json::as_str)
                .filter(|s| s.len() <= 1024)
                .map(|s| s.to_owned());
            crate::credentials::clear(&mut response.body);
            let next = next.ok_or_else(|| io::Error::new(
                io::ErrorKind::InvalidData, "CLOB wallet open orders cursor missing or invalid",
            ))?;
            if next.is_empty() || next == "LTE=" { return Ok(rows); }
            if !seen_cursors.insert(next.clone()) {
                return Err(io::Error::other("CLOB wallet open orders cursor repeated"));
            }
            cursor = Some(next);
        }
        Err(io::Error::other("CLOB wallet open orders paging limit"))
    }

    fn collateral_balance(&self, wallet: Wallet, time: u64) -> io::Result<String> {
        let response = self.get(&wallet.balance_path("COLLATERAL", None), time)?;
        if response.status == 200 {
            if let Ok(value) = response.body.str_field("balance") {
                if let Ok(units) = value.parse::<alloy_primitives::U256>() {
                    return Ok(units.to_string());
                }
            }
        }
        Err(io::Error::other("CLOB collateral balance unavailable"))
    }

    pub(crate) fn submit(
        &self,
        order: &SignedOrder,
        timestamp_s: u64,
        fence: &mut FirstWrite<'_>,
    ) -> io::Result<Pending> {
        self.request(
            self.http.connect_order()?,
            Method::POST,
            "/order",
            order.body.as_bytes(),
            timestamp_s,
            Some(fence),
        )
    }

    pub(crate) fn cancel(
        &self,
        order_hash: alloy_primitives::B256,
        timestamp_s: u64,
        fence: &mut FirstWrite<'_>,
    ) -> io::Result<Pending> {
        let body = Json::object().set("orderID", Json::str(format!("{order_hash:#x}"))).canonical_string();
        // Repeated cancellations can target the same hash. A fresh channel
        // keeps an earlier attempt's reply from proving this refusal.
        self.request(self.http.connect()?, Method::DELETE, "/order", body.as_bytes(), timestamp_s, Some(fence))
    }

    pub(crate) fn get(&self, path: &str, time_s: u64) -> io::Result<crate::native_http::Response> {
        self.request(self.connect(path)?, Method::GET, path, &[], time_s, None)?.read()
    }

    pub(super) fn cancel_get(&self, path: &str, time_s: u64) -> io::Result<crate::native_http::Response> {
        self.request(self.http.connect()?, Method::GET, path, &[], time_s, None)?.read_placement()
    }

    fn request(
        &self,
        session: Session,
        method: Method,
        path: &str,
        body: &[u8],
        timestamp: u64,
        gate: Option<&mut FirstWrite<'_>>,
    ) -> io::Result<Pending> {
        // Bind the live L2 authorization after network waits. Controlled
        // signatures use their fixed fixture clock.
        let timestamp = if matches!(self.http.target, crate::native_http::Target::Production(_)) {
            u64::try_from(crate::jsonutil::now_ns() / 1_000_000_000).map_err(io::Error::other)?
        } else { timestamp };
        let signature = Zeroizing::new(
            l2_signature(
                &self.secret,
                timestamp,
                method.as_str(),
                path.split('?').next().unwrap_or(path),
                body,
            )
            .map_err(io::Error::other)?,
        );
        let when = timestamp.to_string();
        let headers = [
            ("Content-Type", "application/json"),
            ("POLY_ADDRESS", self.address.as_str()),
            ("POLY_SIGNATURE", signature.as_str()),
            ("POLY_TIMESTAMP", when.as_str()),
            ("POLY_API_KEY", self.owner.as_str()),
            ("POLY_PASSPHRASE", self.passphrase.as_str()),
        ];
        self.http
            .send_application(session, method, path, &headers, body, gate)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::polymarket::signing::SignedOrder;
    use myrmeon_core::json::Json;
    use rustls::pki_types::{pem::PemObject, PrivateKeyDer};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;

    pub(crate) fn enable_test_write_reuse(clob: &Clob) {
        assert!(matches!(clob.http.target, crate::native_http::Target::Controlled(a) if a.ip().is_loopback()));
        assert!(clob.http.write_slot.set(Some(Default::default())).is_ok());
    }

    pub(crate) fn peer(tcp: TcpStream) -> rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let certificate = CertificateDer::from_pem_slice(include_bytes!(
            "../../tests/binance_fixture/localhost.pem"
        ))
        .unwrap();
        let key = PrivateKeyDer::from_pem_slice(include_bytes!(
            "../../tests/binance_fixture/localhost-test-key.pem"
        ))
        .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
        rustls::StreamOwned::new(
            rustls::ServerConnection::new(Arc::new(server)).unwrap(),
            tcp,
        )
    }

    pub(crate) fn controlled_wallet_snapshot(
        wallet: Wallet, key: &SigningKey, private_available: bool, public_available: bool,
    ) -> Json {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let api_owner = "00000000-0000-0000-0000-000000000000";
        let clob_peer = std::thread::spawn(move || {
            let routes = if private_available { vec!["/auth/api-keys", "/balance-allowance"] }
                else { vec!["/auth/api-keys"] };
            for route in routes {
                let mut conn = peer(listener.accept().unwrap().0);
                let head = request_head(&mut conn);
                assert!(head.starts_with(&format!("GET {route}")), "{head}");
                assert!(head.to_ascii_lowercase().contains(&format!("poly_address: {:#x}", wallet.signer)));
                let body = if route == "/balance-allowance" {
                    assert!(head.contains(&format!("asset_type=COLLATERAL&signature_type={}", wallet.kind as u8)));
                    r#"{"balance":"4000123"}"#.to_owned()
                } else {
                    format!(r#"{{"apiKeys":["{api_owner}"]}}"#)
                };
                respond(&mut conn, if private_available { "200 OK" } else { "401 Unauthorized" }, &body);
            }
        });
        let rpc = TcpListener::bind("127.0.0.1:0").unwrap();
        let rpc_url = format!("http://{}/", rpc.local_addr().unwrap());
        let polygon_peer = std::thread::spawn(move || {
            for action in ["eth_chainId", "eth_getCode", "owner", "eth_chainId", "balance"] {
                let mut conn = rpc.accept().unwrap().0;
                conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let head = request_head(&mut conn);
                let len = head.lines().filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .unwrap().1.trim().parse().unwrap();
                let mut body = vec![0; len];
                conn.read_exact(&mut body).unwrap();
                let request = Json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
                let method = request.str_field("method").unwrap();
                let params = request.get("params").unwrap().as_array().unwrap();
                let value = match action {
                    "eth_chainId" => { assert_eq!(method, action); "0x89".to_owned() }
                    "eth_getCode" => {
                        assert_eq!(method, action);
                        assert_eq!(params[0].as_str(), Some(format!("{:#x}", wallet.funder).as_str()));
                        "0x6001600055".to_owned()
                    }
                    "owner" => {
                        assert_eq!(method, "eth_call");
                        assert_eq!(params[0].str_field("to"), Ok(format!("{:#x}", wallet.funder).as_str()));
                        assert_eq!(params[0].str_field("data"), Ok("0x8da5cb5b"));
                        format!("0x{:0>64}", alloy_primitives::hex::encode(wallet.signer))
                    }
                    _ => {
                        assert_eq!(method, "eth_call");
                        assert_eq!(params[0].str_field("data"),
                            Ok(format!("0x70a08231{:0>64}", alloy_primitives::hex::encode(wallet.funder)).as_str()));
                        format!("0x{:064x}", 4_000_123)
                    }
                };
                respond(&mut conn, "200 OK", &format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{value}"}}"#));
            }
        });
        let clob = Clob::controlled(endpoint, include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
            format!("{:#x}", wallet.signer), api_owner.into(), b"public-fixture-only".to_vec(), "fixture".into(),
            Duration::from_secs(5)).unwrap();
        let agent = ureq::Agent::new_with_config(ureq::config::Config::builder().proxy(None)
            .timeout_global(Some(Duration::from_secs(5))).build());
        let polygon = Polygon { agent: &agent, url: &rpc_url };
        let snapshot = account_read(wallet, key, Some(&clob), Some(&polygon), |url| {
            assert!(url.starts_with(&format!("https://data-api.polymarket.com/v2/positions?user={:#x}&", wallet.funder)));
            assert!(!url.contains(&format!("{:#x}", wallet.signer)));
            if !public_available { return Err(io::ErrorKind::ConnectionRefused.into()); }
            Ok(Json::object().set("data", Json::array(vec![Json::object()
                .set("proxy_wallet", Json::str(format!("{:#x}", wallet.funder)))
                .set("token_id", Json::str("512")).set("current_size", Json::str("2.500001"))]))
                .set("pagination", Json::object().set("next_cursor", Json::Null)))
        }).unwrap();
        clob_peer.join().unwrap();
        polygon_peer.join().unwrap();
        snapshot
    }

    pub(crate) fn request_head(stream: &mut impl Read) -> String {
        let mut head = Vec::new();
        let mut value = [0; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut value).unwrap();
            head.push(value[0]);
        }
        String::from_utf8(head).unwrap()
    }

    pub(crate) fn respond(stream: &mut impl Write, status: &str, body: &str) {
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        stream.flush().unwrap();
    }

    #[test]
    fn native_peer_observes_exact_http_body_and_l2_or_zero_http_after_stop() {
        let rows = Json::parse(include_str!("../../tests/fixtures/polymarket-eoa.json")).unwrap();
        let smart = Json::parse(include_str!("../../tests/fixtures/polymarket-wallet-sdk.json")).unwrap();
        let example = smart.get("examples").unwrap().as_array().unwrap().iter()
            .find(|row| row.str_field("wallet") == Ok("BEACON_DEPOSIT")).unwrap();
        let body = example.get("body").unwrap().canonical_string();
        let smart_row = Json::object().set("maker", smart.get("signer").unwrap().clone())
            .set("body", Json::str(&body)).set("order_hash", example.get("order_hash").unwrap().clone())
            .set("l2", Json::str(l2_signature(b"public-fixture-only", 1700000000, "POST", "/order", body.as_bytes()).unwrap()));
        for (row, stop) in rows
            .get("examples")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r, false))
            .chain(
                rows.get("examples")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .iter()
                    .take(1)
                    .map(|r| (r, true)),
            )
            .chain([(&smart_row, false), (&smart_row, true)])
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = listener.local_addr().unwrap();
            let (sent, wire) = mpsc::channel();
            let join = std::thread::spawn(move || {
                let (tcp, _) = listener.accept().unwrap();
                let mut conn = peer(tcp);
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                    if let Some(h) = data.windows(4).position(|v| v == b"\r\n\r\n") {
                        let headers = std::str::from_utf8(&data[..h]).unwrap();
                        let len = headers
                            .lines()
                            .find_map(|r| {
                                let (k, v) = r.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap();
                        if data.len() == h + 4 + len {
                            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
                            conn.flush().unwrap();
                            break;
                        }
                    }
                }
                sent.send(data).unwrap();
            });
            let native = Clob::controlled(
                endpoint,
                include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
                row.str_field("maker").unwrap().into(),
                "00000000-0000-0000-0000-000000000000".into(),
                b"public-fixture-only".to_vec(),
                "fixture".into(),
                Duration::from_secs(5),
            )
            .unwrap();
            let order = SignedOrder {
                order_hash: row.str_field("order_hash").unwrap().into(),
                body: row.str_field("body").unwrap().into(),
            };
            let mut calls = 0;
            let mut first = |op: &mut dyn FnMut() -> io::Result<usize>| {
                calls += 1;
                if stop {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    op()
                }
            };
            let result = native.submit(&order, 1700000000, &mut first);
            if stop {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap().read().unwrap().status, 200);
            }
            let bytes = wire.recv_timeout(Duration::from_secs(7)).unwrap();
            join.join().unwrap();
            if stop {
                assert!(bytes.is_empty());
                assert_eq!(calls, 1);
                continue;
            }
            let (head, body) = std::str::from_utf8(&bytes)
                .unwrap()
                .split_once("\r\n\r\n")
                .unwrap();
            assert!(head.starts_with("POST /order HTTP/1.1\r\n"));
            assert!(head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .any(|(k, v)| k.eq_ignore_ascii_case("poly_signature")
                    && v.trim() == row.str_field("l2").unwrap()));
            assert_eq!(body, order.body);
            assert!(calls >= 2);
        }
    }
}
