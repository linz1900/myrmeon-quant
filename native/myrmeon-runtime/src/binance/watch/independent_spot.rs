//! The native path reconciles the writer's confirmed inventory and Journal
//! against signed account-wide and per-symbol reads. Legacy counted envelopes
//! remain isolated to the original local controlled profile.
use super::*;
use myrmeon_core::core::{
    EconomicCore, IndependentSpotEvidence, SpotInventoryPage, SpotInventoryScan,
};
use myrmeon_core::event::SpotFeePolicy;
use myrmeon_core::ids::{Digest, Mode};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle};

// Public test vectors of the isolated loopback peer. Never accept a different
// signing key under a grant for this single controlled revision.
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) const FIXTURE_KEY: &str = "fixture-rc4-history";
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
const FIXTURE_SECRET: &str = "fixture-rc4-history-secret";

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn check_fixture(native: &NativeConfig, uid: i64) -> Result<()> {
    let path = native
        .fixture_credentials
        .as_ref()
        .ok_or_else(unavailable)?;
    let row = jsonutil::load(path).map_err(|_| unavailable())?;
    row.config_fields(
        "controlled history credential",
        &[
            "account_scope",
            "account_uid",
            "credential_revision",
            "api_key",
            "hmac_secret",
        ],
    )?;
    if row.str_field("account_scope")? != "synthetic"
        || row.int_field("account_uid")? != uid
        || row.str_field("credential_revision")? != "test credential revision"
        || row.str_field("api_key")? != FIXTURE_KEY
        || row.str_field("hmac_secret")? != FIXTURE_SECRET
    {
        return Err(unavailable());
    }
    Ok(())
}

// A missing writer never authorizes an independent order. The account
// and funds locks belong to the existing adapter, even for a read.
fn leased_writer(native: &NativeConfig) -> Result<(Arc<Client>, i64, i64)> {
    let guard = native.history_writer.lock().map_err(|_| unavailable())?;
    let (weak, uid, revision) = guard.as_ref().ok_or_else(unavailable)?;
    Ok((weak.upgrade().ok_or_else(unavailable)?, *uid, *revision))
}

impl NativeConfig {
    pub(crate) fn history_target(&self, mode: Mode) -> bool {
        match (&self.endpoint, mode) {
            (Endpoint::Local(addr, _), Mode::LiveControlled) => addr.ip().is_loopback(),
            (Endpoint::Official(wire::ProductionVenue::BinanceSpot), Mode::Live) => true,
            _ => false,
        }
    }

    pub(crate) fn native_spot_history_required(&self, cfg: &ServiceConfig) -> bool {
        native_required(cfg)
    }

    pub(crate) fn independent_writer_endpoint(
        &self,
        cfg: &ServiceConfig,
        uid: i64,
        binding: Digest,
    ) -> Result<String> {
        let (client, _, _) = leased_writer(self)?;
        let configured = cfg.binance.as_ref().ok_or_else(unavailable)?;
        if !Arc::ptr_eq(&self.history_writer, &configured.history_writer) {
            return Err(unavailable());
        }
        verify_identity(cfg, configured, &client, uid, binding)?;
        Ok(client.http.target.label())
    }
}

fn native_required(cfg: &ServiceConfig) -> bool {
    cfg.mode != Mode::LiveControlled
        || cfg.account != "synthetic"
        || cfg.recovery.as_ref().is_some_and(|r| {
            r.get("native_client_inventory").is_some()
                || r.get("native_client_inventory_sha256").is_some()
                || r.bool_field("native_client_range") == Ok(true)
        })
}

// A live opening must belong to the exact writer checked by the Service.
// Matching account names or two active leases cannot substitute for that link.
pub(super) fn writer_origin(
    cfg: &ServiceConfig,
    native: &NativeConfig,
    client: &Arc<Client>,
    uid: i64,
) -> Result<Arc<NativeHistoryOrigin>> {
    let origin = native.native_history_origin(cfg)?;
    let holder = native.history_origin.lock().map_err(|_| unavailable())?;
    let (writer, current) = holder.as_ref().ok_or_else(unavailable)?;
    if !writer.ptr_eq(&Arc::downgrade(client))
        || !Arc::ptr_eq(current, &origin)
        || origin.uid != uid.to_string()
        || origin.symbols != client.scope.instruments
    {
        return Err(unavailable());
    }
    Ok(origin)
}

pub(super) fn verify_identity(
    cfg: &ServiceConfig,
    native: &NativeConfig,
    client: &Arc<Client>,
    uid: i64,
    binding: Digest,
) -> Result<()> {
    if uid <= 0
        || !native.history_target(cfg.mode)
        || client.scope.live != (cfg.mode == Mode::Live)
        || cfg.product != Product::Spot
        || client.scope.product != Product::Spot
        || client.scope.account.as_str() != cfg.account
        || client.scope.venue.as_str() != cfg.venue_name
        || client.scope.quote.as_str() != cfg.quote
        || client.scope.timeline.as_str() != cfg.timeline
        || client.scope.symbols()? != client.scope.instruments
        || client.stopping.load(Ordering::Acquire)
        || !match (&native.endpoint, client.http.target) {
            (Endpoint::Local(expected, _), wire::Target::Controlled(actual)) => {
                *expected == actual && actual.ip().is_loopback()
            }
            (
                Endpoint::Official(wire::ProductionVenue::BinanceSpot),
                wire::Target::Production(wire::ProductionVenue::BinanceSpot),
            ) => true,
            _ => false,
        }
    {
        return Err(unavailable());
    }
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if native.credential.is_none() {
        check_fixture(native, uid)?;
        return if client.credential.is_none()
            && client.key.as_str() == FIXTURE_KEY
            && client.secret.as_str() == FIXTURE_SECRET
            && binding == IndependentSpotEvidence::fixture_binding(uid)
        {
            Ok(())
        } else {
            Err(unavailable())
        };
    }
    let (writer, observed, revision) = leased_writer(native)?;
    let lane = match cfg.mode {
        Mode::Live => cfg.live_config_digest,
        Mode::LiveControlled => cfg.controlled_spot_digest,
        _ => None,
    }
    .ok_or_else(unavailable)?;
    if !Arc::ptr_eq(client, &writer)
        || observed != uid
        || native.fixture_credentials.is_some()
        || native
            .credential
            .as_ref()
            .is_none_or(|r| r.revision() != revision)
        || (cfg.mode == Mode::LiveControlled
            && binding
                != IndependentSpotEvidence::controlled_account_binding(
                    &cfg.account,
                    uid,
                    revision,
                    lane,
                ))
        || crate::credentials::capital_credential_binding(cfg)? != binding
    {
        return Err(unavailable());
    }
    client
        .credential
        .as_ref()
        .filter(|lease| lease.can_write)
        .ok_or_else(unavailable)?
        .require_scope(&uid.to_string())?;
    if native_required(cfg) {
        writer_origin(cfg, native, client, uid)?;
    }
    Ok(())
}

pub(super) fn read(client: &Client, request: RequestSpec) -> Result<Json> {
    if request.method != Method::GET {
        return Err(unavailable());
    }
    let response = client
        .start(&request, None)
        .and_then(Pending::read_controlled_spot_history)
        .map_err(|_| unavailable())?;
    Ok(response.body)
}

pub(super) fn check_fee_scope(
    instrument: &InstrumentId,
    commission: &Json,
    uid: i64,
) -> Result<()> {
    if commission.get("uid").is_some() && commission.int_field("uid")? != uid {
        return Err(unavailable());
    }
    BinanceTransport::check_commission(instrument, commission)
}

#[test]
fn counted_spot_commission_requires_matching_scope_and_known_debit_asset() {
    let instrument = InstrumentId::new("ETHUSDT").unwrap();
    let row = Json::parse(r#"{"symbol":"ETHUSDT","uid":17,"discount":{"enabledForAccount":true,"enabledForSymbol":false}}"#).unwrap();
    assert!(check_fee_scope(&instrument, &row, 17).is_ok());
    assert!(check_fee_scope(&instrument, &row, 18).is_err());
    assert!(check_fee_scope(
        &instrument,
        &row.clone().set("symbol", Json::str("BTCUSDT")),
        17
    )
    .is_err());
    let discount = row
        .get("discount")
        .unwrap()
        .clone()
        .set("enabledForSymbol", Json::Bool(true));
    assert!(check_fee_scope(&instrument, &row.clone().set("discount", discount), 17).is_err());
    assert!(check_fee_scope(&instrument, &row.set("discount", Json::object()), 17).is_err());
}

fn wallet_time_valid(started_ms: i64, first_ms: i64, cut_ms: i64, finished_ms: i64) -> bool {
    (started_ms..=first_ms).contains(&cut_ms)
        && finished_ms >= first_ms
        && (0..1000).contains(&finished_ms.saturating_sub(cut_ms))
}

impl BinanceTransport {
    pub(super) fn controlled_history_client<'a>(
        cfg: &'a ServiceConfig,
        core: &EconomicCore,
        clock: &AuthorityClockHandle,
        credential_revision: Digest,
    ) -> Result<(Arc<Client>, &'a NativeConfig, i64, Digest)> {
        let native = cfg.binance.as_ref().ok_or_else(unavailable)?;
        if !native.history_target(cfg.mode)
            || cfg.product != Product::Spot
            || cfg.venue_name != "binance"
        {
            return Err(unavailable());
        }
        let head = core.last_event_id().ok_or_else(unavailable)?;
        let grant = core.capital().confirmed_grant().ok_or_else(unavailable)?;
        let config = core.config();
        let domain = &config.descriptor;
        let extra = core.additional_instrument_bases().collect::<Vec<_>>();
        if domain.account.as_str() != cfg.account
            || domain.venue.as_str() != cfg.venue_name
            || domain.mode != cfg.mode
            || domain.product != cfg.product
            || domain.risk_domain.as_str() != cfg.risk_domain
            || domain.domain_id.as_str() != cfg.domain_id
            || config.logical_run.as_str() != cfg.logical_run
            || domain.instrument.as_str() != cfg.instrument
            || config.base.as_str() != cfg.base
            || config.quote.as_str() != cfg.quote
            || config.fee_bps != cfg.fee_bps
            || !(domain.spot_fees == SpotFeePolicy::Quote
                || native_required(cfg) && domain.spot_fees == SpotFeePolicy::Base)
            || domain.spot_fees != cfg.spot_fees
            // The counted protocol has no independent singleton opening.
            || (extra.is_empty() && (!native_required(cfg) || native.credential.is_none()))
            || cfg.spot_instruments.len() != extra.len()
            || extra.iter().any(|(symbol, base)| {
                cfg.spot_instruments
                    .get(symbol.as_str())
                    .is_none_or(|(name, _)| name != base.as_str())
                    || !grant.instruments.contains(*symbol)
            })
            || grant.instruments.len() != 1 + extra.len()
            || !grant.instruments.contains(&domain.instrument)
            || core.pending_capital_receipt().is_some()
            || credential_revision != grant.credential_binding
            || !grant.contains_time((clock.contract_now_ns() / 1_000_000) as u64)
        {
            return Err(unavailable());
        }
        let (client, uid) = if native.credential.is_some() {
            let (client, uid, _) = leased_writer(native)?;
            (client, uid)
        } else {
            #[cfg(all(
                feature = "capital-controlled-fixtures",
                feature = "client-range-fixtures"
            ))]
            {
                let (_, uid) = Self::controlled_spot_target(cfg)?;
                check_fixture(native, uid)?;
                (
                    Self::connect(cfg, native, Arc::new(|_| true), true, false)?,
                    uid,
                )
            }
            #[cfg(not(all(
                feature = "capital-controlled-fixtures",
                feature = "client-range-fixtures"
            )))]
            return Err(unavailable());
        };
        verify_identity(cfg, native, &client, uid, credential_revision)?;
        if client.scope.instruments != grant.instruments {
            return Err(unavailable());
        }

        Ok((client, native, uid, head))
    }

    #[cfg(all(
        feature = "client-range-fixtures",
        feature = "capital-controlled-fixtures"
    ))]
    /// Synchronous controlled read. No write request, live endpoint or local
    /// order/trade identifier participates in selecting the venue history.
    pub(crate) fn controlled_independent_spot(
        cfg: &ServiceConfig,
        core: &EconomicCore,
        clock: &AuthorityClockHandle,
        credential_revision: Digest,
    ) -> Result<(IndependentSpotEvidence, Json, Vec<Json>, Json)> {
        Self::prepare_spot_history(cfg, core, clock, credential_revision)?()
    }

    /// Bind the immutable read scope on the owner thread. Native history
    /// compares the exact retained economic prefix, never a mutable owner.
    pub(crate) fn prepare_spot_history(
        cfg: &ServiceConfig,
        core: &EconomicCore,
        clock: &AuthorityClockHandle,
        credential_revision: Digest,
    ) -> Result<
        impl FnOnce() -> Result<(IndependentSpotEvidence, Json, Vec<Json>, Json)> + Send + 'static,
    > {
        let (client, _, uid, head) =
            Self::controlled_history_client(cfg, core, clock, credential_revision)?;
        let grant = core
            .capital()
            .confirmed_grant()
            .ok_or_else(unavailable)?
            .clone();
        let projection = if native_required(cfg) {
            Some(spot_history_scan::NativePrefix::capture(
                cfg, core, &client, uid,
            )?)
        } else {
            None
        };
        let clock = clock.clone();
        let lane = cfg.clone();
        Ok(move || {
            let cfg = &lane;
            let native = cfg.binance.as_ref().ok_or_else(unavailable)?;
            if let Some(prefix) = projection {
                let result = prefix.collect(cfg, &client, &clock, head, credential_revision)?;
                verify_identity(cfg, native, &client, uid, credential_revision)?;
                if !grant.contains_time((clock.contract_now_ns() / 1_000_000) as u64)
                    || clock.now().ticks_ns >= result.0.valid_until_mono_ns()
                {
                    return Err(unavailable());
                }
                return Ok(result);
            }
            let observed = clock.now();
            let started_ms = clock.utc_now_ns() / 1_000_000;
            // A signed discriminator keeps ordinary monitor arrays separate
            // from complete counted pages, even when requests interleave.
            let counted = |mut request: RequestSpec, phase: &str| {
                if native.credential.is_some() {
                    request.fields.push(("controlledHistory", phase.to_owned()));
                }
                read(&client, request)
            };
            let wallet = counted(get("/api/v3/account"), "begin")?;
            // A later response cannot make a future-dated opening wallet valid.
            let first_ms = clock.utc_now_ns() / 1_000_000;
            let opens = counted(get("/api/v3/openOrders"), "counted")?;
            let mut history = Vec::new();
            for instrument in &grant.instruments {
                let mut request = get("/api/v3/myTrades");
                request.fields = vec![
                    ("symbol", instrument.as_str().to_owned()),
                    ("fromId", "0".into()),
                    ("limit", "1000".into()),
                ];
                history.push(counted(request, "counted")?);
            }
            // Recheck debit assets inside the same wallet bracket. A startup
            // observation cannot prove that a discount is still disabled.
            if native.credential.is_some() {
                for instrument in &grant.instruments {
                    let commission = counted(Self::commission_request(instrument), "counted")?;
                    check_fee_scope(instrument, &commission, uid)?;
                }
            }
            let closing_opens = counted(get("/api/v3/openOrders"), "counted")?;
            let after = counted(get("/api/v3/account"), "end")?;
            verify_identity(cfg, native, &client, uid, credential_revision)?;
            for page in [&opens, &closing_opens] {
                page.config_fields(
                    "controlled Spot open page",
                    &["uid", "updateTime", "cursor", "nextCursor", "orders"],
                )?;
                if page.int_field("uid")? != uid
                    || page.get("cursor") != Some(&Json::Null)
                    || page.get("nextCursor") != Some(&Json::Null)
                    || page.int_field("updateTime")? != wallet.int_field("updateTime")?
                {
                    return Err(unavailable());
                }
            }
            let inventory = opens.get("orders").ok_or_else(unavailable)?;
            spot_history_scan::stable_opens(
                inventory,
                closing_opens.get("orders").ok_or_else(unavailable)?,
            )?;
            if history
                .iter()
                .zip(&grant.instruments)
                .any(|(page, symbol)| page.str_field("symbol") != Ok(symbol.as_str()))
            {
                return Err(unavailable());
            }
            let balances = wallet.get("balances").ok_or_else(unavailable)?.clone();
            let scan = SpotInventoryScan {
                account: client.scope.account.clone(),
                venue: client.scope.venue.clone(),
                native_uid: uid,
                wallet,
                after: Some(after),
                pages: vec![SpotInventoryPage {
                    cursor: None,
                    next_cursor: None,
                    observed_ms: opens.int_field("updateTime")?,
                    orders: rows(inventory)?.clone(),
                }],
            };
            let cut = IndependentSpotEvidence::new(
                scan,
                history.clone(),
                credential_revision,
                head,
                observed,
            )?;
            let cut = match &native.credential {
                Some(reference) => cut.with_controlled_identity(
                    reference.revision(),
                    cfg.controlled_spot_digest.ok_or_else(unavailable)?,
                )?,
                None => cut,
            };
            let finished_ms = clock.utc_now_ns() / 1_000_000;
            if !cut.has_history_counts()
                || !wallet_time_valid(started_ms, first_ms, cut.observed_ms(), finished_ms)
                || clock.now().ticks_ns >= cut.valid_until_mono_ns()
                || !grant.contains_time((clock.contract_now_ns() / 1_000_000) as u64)
            {
                return Err(unavailable());
            }
            Ok((cut, opens, history, balances))
        })
    }
}

#[test]
fn rc4_counted_wallet_time_requires_the_opening_interval() {
    assert!(wallet_time_valid(100, 110, 100, 1099));
    assert!(wallet_time_valid(100, 110, 110, 350));
    assert!(wallet_time_valid(100, 100, 100, 100));
    assert!(!wallet_time_valid(100, 110, 99, 350));
    assert!(!wallet_time_valid(100, 110, 111, 350));
    assert!(!wallet_time_valid(100, 110, 101, 109));
    assert!(!wallet_time_valid(100, 110, 100, 1100));
}
