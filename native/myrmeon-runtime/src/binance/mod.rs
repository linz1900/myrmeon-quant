//! Binance Spot and USD-M REST orders. Gateway owns all order writes.
mod account;
mod frontier;
mod watch;
pub(crate) mod retained;
pub(crate) use account::CapitalWalletEvidenceError;
mod order_list;
mod orders;
mod precision;
mod recovery;
mod reports;
pub(crate) use recovery::{collect_recovery_report, NativeHistoryOrigin, StartupConstraints};
#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "client-range-fixtures"))]
pub(crate) use tests::rv1_placement_peer::PlacementPeer;
#[cfg(all(test, feature = "capital-controlled-fixtures"))]
pub(crate) use tests::t16_spot_peer;
use crate::native_http as wire;

use crate::adapter::VenueAdapterEvent;
use crate::credentials::{Lease, Reference};
use crate::gateway::{FirstWrite, VenueTransport};
use crate::{jsonutil, protocol, service::ServiceConfig};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{BuyBudget, VenueReportKind as Kind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{AccountId, AssetId, ClientOrderId, InstrumentId, Product, Side, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::perp::{PerpOrderOptions, PositionSide};
use myrmeon_core::time::TimelineId;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use orders::{OrderTerms, TradingRules, ALGO_PATH};
use reports::Tracker;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ureq_proto::http::Method;
use wire::{Http, Pending, Response};
use zeroize::Zeroizing;

/// Map an authenticated native Binance execution route to its public market-data identity.
pub(crate) fn public_execution_source(product: Product, execution_venue: &str) -> Option<&'static str> {
    match (execution_venue, product) {
        ("binance", Product::Spot) => Some("binance-spot"),
        ("binance", Product::Perpetual) => Some("binance-usdm"),
        _ => None,
    }
}

fn invalid(message: &'static str) -> EconError {
    EconError::InvalidInput(message.into())
}

fn conflict(what: &'static str) -> EconError {
    EconError::Conflict { what }
}

#[derive(Clone, Debug)]
pub struct NativeConfig {
    endpoint: Endpoint,
    fixture_credentials: Option<PathBuf>,
    // Clones in the same Service may borrow its confirmed writer for read-only
    // history. Never open a second account lease or extend the writer lifetime.
    history_writer: Arc<Mutex<Option<(std::sync::Weak<Client>, i64, i64)>>>,
    history_origin: Arc<Mutex<Option<(std::sync::Weak<Client>, Arc<NativeHistoryOrigin>)>>>,
    pub(crate) credential: Option<Reference>,
    timing: NetworkTiming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NetworkTiming {
    recv_window_ms: i64,
    timeout: Duration,
}

impl Default for NetworkTiming {
    fn default() -> Self {
        Self { recv_window_ms: 5000, timeout: Duration::from_secs(5) }
    }
}

impl NetworkTiming {
    fn parse(venue: &Json) -> Result<Self> {
        let defaults = Self::default();
        let timing = |key, default| venue.get(key).map(|_| venue.int_field(key)).transpose()
            .map(|value| value.unwrap_or(default));
        let recv_window_ms = timing("recv_window_ms", defaults.recv_window_ms)?;
        let timeout_ms = timing("timeout_ms", defaults.timeout.as_millis() as i64)?;
        if !(1..=60_000).contains(&recv_window_ms) || !(1..=60_000).contains(&timeout_ms) {
            return Err(invalid("invalid Binance network timing"));
        }
        Ok(Self { recv_window_ms, timeout: Duration::from_millis(timeout_ms as u64) })
    }
}

#[test]
fn account_timing_uses_the_same_defaults_and_validated_overrides_as_service() {
    assert_eq!(NetworkTiming::parse(&Json::object()).unwrap(), NetworkTiming::default());
    let row = Json::object().set("recv_window_ms", Json::int(2350)).set("timeout_ms", Json::int(1234));
    let timing = NetworkTiming::parse(&row).unwrap();
    assert_eq!(timing.timeout, Duration::from_millis(1234));
    let request = RequestSpec {
        method: Method::GET, path: "/api/v3/account", fields: Vec::new(),
    };
    let query = request.signed_query(b"local-vector", 1000, timing.recv_window_ms);
    assert!(query.split('&').any(|pair| pair == "recvWindow=2350"));
    assert!(NetworkTiming::parse(&row.set("recv_window_ms", Json::str("2350"))).is_err());
}

#[derive(Clone, Debug)]
enum Endpoint {
    Local(SocketAddr, PathBuf),
    Official(wire::ProductionVenue),
}

impl NativeConfig {
    #[cfg(test)]
    pub fn parse(venue: &Json) -> Result<Option<Self>> { Self::from_target(venue, None) }

    pub(crate) fn from_target(venue: &Json, official: Option<wire::ProductionVenue>) -> Result<Option<Self>> {
        match venue.get("adapter") {
            None | Some(Json::Str(_))
                if venue.str_field("adapter").unwrap_or("CONTROLLED") == "CONTROLLED" =>
            {
                return Ok(None)
            }
            Some(Json::Str(tag)) if tag == "BINANCE_NATIVE_LOOPBACK" && official.is_none() => {}
            Some(Json::Str(tag)) if tag == "BINANCE_NATIVE_LIVE" && matches!(official, Some(wire::ProductionVenue::BinanceSpot | wire::ProductionVenue::BinanceUsdM)) => {}
            _ => return Err(invalid("unknown venue adapter")),
        }
        let endpoint = if let Some(site) = official {
            site.validate_config(venue)?;
            Endpoint::Official(site)
        } else {
            let address: SocketAddr = venue.str_field("addr")?.parse()
                .map_err(|_| invalid("native peer requires a numeric loopback address"))?;
            if !address.ip().is_loopback() || address.port() == 0 {
                return Err(invalid("native peer requires a numeric loopback address"));
            }
            Endpoint::Local(address, venue.str_field("ca_der")?.into())
        };
        let timing = NetworkTiming::parse(venue)?;
        let credential = Reference::parse(venue)?;
        let fixture_credentials = venue.get("fixture_credentials")
            .map(|_| venue.str_field("fixture_credentials").map(PathBuf::from)).transpose()?;
        if credential.is_some() == fixture_credentials.is_some() {
            return Err(invalid("exactly one controlled credential source required"));
        }
        Ok(Some(Self {
            endpoint,
            fixture_credentials,
            history_writer: Default::default(),
            history_origin: Default::default(),
            credential,
            timing,
        }))
    }

    pub(crate) fn local_synthetic(&self) -> bool {
        matches!(self.endpoint, Endpoint::Local(addr, _) if addr.ip().is_loopback())
            && self.credential.is_none() && self.fixture_credentials.is_some()
    }

    pub(crate) fn network_timing(&self) -> NetworkTiming { self.timing }
}

/// Authenticates only the fixed account-read endpoints, independently of any
/// Trading Service, allocation, recovery owner, or Gateway write permission.
pub(crate) fn verify_live_identity(product: Product, key: &str, secret: &str, timing: NetworkTiming) -> Result<String> {
    with_account_read(product, key, secret, timing, |query| account::account_identity(product, query)).map(|(scope, _, _, _)| scope)
}

pub(crate) fn read_live_fees(product: Product, key: &str, secret: &str, scope: &str, symbol: &str) -> Result<i64> {
    with_account_read(product, key, secret, NetworkTiming::default(), |query| {
        account::verified_fee_bps(product, scope, symbol, query)
    }).map(|(bps, _, _, _)| bps)
}

pub(crate) fn read_live_account(product: Product, key: &str, secret: &str, timing: NetworkTiming) -> Result<Json> {
    use crate::credentials::{read_observed, read_unavailable};
    let (snapshot, tls, authenticated, denied) =
        with_account_read(product, key, secret, timing, |query| Ok(account::account_snapshot(product, query)))?;
    Ok(snapshot
        .set("timeout_ms", Json::int(timing.timeout.as_millis() as i64))
        .set("recv_window_ms", Json::int(timing.recv_window_ms))
        .set("network", if tls { read_observed(Json::str("TLS_ESTABLISHED")) }
            else { read_unavailable("VENUE_TLS_NOT_ESTABLISHED") })
        .set("private_authentication", if denied { read_unavailable("BINANCE_ACCESS_DENIED_2015") }
            else if authenticated { read_observed(Json::str("SIGNED_READ_ACCEPTED")) }
            else { read_unavailable("NO_SIGNED_READ_ACCEPTED") }))
}

fn with_account_read<T>(product: Product, key: &str, secret: &str, timing: NetworkTiming, read: impl FnOnce(&mut dyn FnMut(RequestSpec) -> Result<Json>) -> Result<T>) -> Result<(T, bool, bool, bool)> {
    let venue = match product {
        Product::Spot => wire::ProductionVenue::BinanceSpot,
        Product::Perpetual => wire::ProductionVenue::BinanceUsdM,
        Product::PredictionClaim => return Err(invalid("unsupported Binance product")),
    };
    let http = Http::account_read(venue, timing.timeout)
        .map_err(|_| invalid("cannot initialize account TLS"))?;
    let mut tls = false;
    let mut authenticated = false;
    let mut denied = false;
    let value = read(&mut |spec| {
        let session = http.connect().map_err(|_| invalid("account TLS connection failed"))?;
        tls = true;
        let signed = Zeroizing::new(spec.signed_query(secret.as_bytes(), jsonutil::now_ns()/1_000_000, timing.recv_window_ms));
        let response = http.send(session, spec.method, spec.path, &signed, key, None)
            .and_then(Pending::read).map_err(|_| invalid("account read unavailable"))?;
        if response.status != 200 {
            denied |= response.body.int_field("code") == Ok(-2015);
            return Err(account_read_refusal(spec.path, response.status, &response.body));
        }
        authenticated = true;
        Ok(response.body)
    })?;
    Ok((value, tls, authenticated, denied))
}

fn account_read_refusal(path: &str, status: u16, body: &Json) -> EconError {
    // Only expose the static endpoint, HTTP status and numeric venue code.
    // An upstream message may echo credentials, query values or account data.
    let code = body.int_field("code").map(|code| code.to_string())
        .unwrap_or_else(|_| "unavailable".to_owned());
    EconError::InvalidInput(format!("Binance account read refused: GET {path}, HTTP {status}, Binance code {code}"))
}

#[test]
fn account_read_refusal_preserves_code_without_echoing_response() {
    let body = Json::object().set("code", Json::int(-2015)).set("msg", Json::str("sensitive"));
    let error = account_read_refusal("/fapi/v3/balance", 401, &body).to_string();
    assert!(error.contains("GET /fapi/v3/balance, HTTP 401, Binance code -2015"));
    assert!(!error.contains("sensitive"));
    assert!(account_read_refusal("/api/v3/account", 403, &Json::Null).to_string().contains("HTTP 403, Binance code unavailable"));
}

type SymbolRules = std::sync::RwLock<BTreeMap<InstrumentId,(String,Option<Arc<TradingRules>>)>>;
impl Scope {
    fn includes(&self,id:&InstrumentId)->bool {
        self.instruments.contains(id) || self.extra.read().is_ok_and(|rows|rows.contains_key(id))
    }
    fn symbols(&self)->Result<BTreeSet<InstrumentId>> {
        let mut all=self.instruments.clone();
        all.extend(self.extra.read().map_err(|_|invalid("symbol registry unavailable"))?.keys().cloned());
        Ok(all)
    }
}
struct Scope {
    extra: SymbolRules,
    live: bool,
    perp_hedge_mode: bool,
    venue: VenueId,
    account: AccountId,
    quote: AssetId,
    timeline: TimelineId,
    product: Product,
    instruments: BTreeSet<InstrumentId>,
}

#[derive(Clone)]
struct NativeOrder {
    client: ClientOrderId,
    instrument: InstrumentId,
    side: Side,
    price: Price,
    qty: Qty,
    reduce_only: bool,
    terms: OrderTerms,
}

impl NativeOrder {
    fn parse(message: &Json, scope: &Scope) -> Result<Self> {
        if message.str_field("type")? != protocol::VENUE_ORDER {
            return Err(invalid("expected approved venue order"));
        }
        let product = match message.get("product") {
            None => Product::Spot,
            Some(_) => Product::parse(message.str_field("product")?)?,
        };
        let instrument = InstrumentId::new(message.str_field("instrument")?)?;
        if product != scope.product || !scope.includes(&instrument) {
            return Err(invalid("native execution scope mismatch"));
        }
        let options = match (product, message.get("perp_options")) {
            (Product::Spot, None) => PerpOrderOptions::default(),
            (Product::Perpetual, Some(value)) => PerpOrderOptions::from_json(value)?,
            _ => return Err(invalid("native order options do not match product")),
        };
        let reduce_only = options.reduce_only;
        let price = Price::parse(message.str_field("price")?)?;
        let qty = Qty::parse(message.str_field("qty")?)?;
        let side = Side::parse(message.str_field("side")?)?;
        let approved = myrmeon_core::native_order::NativeOrder::read(message)?;
        let terms = OrderTerms::new(product, side, reduce_only, approved)?;
        terms.validate_position_mode(scope.perp_hedge_mode, side, reduce_only)?;
        terms.validate_close_binding(product, reduce_only, options.close_only)?;
        let close_authority = message.config_str("close_authority_ref")?;
        if options.close_only != close_authority.is_some()
            || close_authority.is_some_and(|authority| authority.trim().is_empty() || authority.len() > 128)
        {
            return Err(invalid("USD-M closePosition requires its trusted whole-position authorization"));
        }
        let estimate = myrmeon_core::perp_execution::PerpEstimate::read(message)?;
        let opening = product == Product::Perpetual && !reduce_only;
        let needs_estimate = opening && (terms.approved.order_type == "MARKET" || terms.approved.price_match.is_some());
        if needs_estimate != estimate.is_some() || opening && !terms.priced && !needs_estimate {
            return Err(invalid("USD-M opening estimate must explicitly match its native order type"));
        }
        if estimate.is_some_and(|estimate| estimate.price != price) {
            return Err(invalid("USD-M opening estimate price differs from approved order"));
        }
        if !price.is_positive() {
            return Err(invalid("nonpositive Binance price or valuation"));
        }
        match (terms.approved.quote_order_qty, BuyBudget::read(message)?) {
            (Some(principal), Some(budget)) if qty == Qty::ZERO && budget.max_principal == principal => (),
            (None, None) if qty.is_positive() => (),
            _ => return Err(invalid("Binance quantity and cash budget do not match approved terms")),
        }
        Ok(Self {
            client: ClientOrderId::from_encoded(message.str_field("client_order_id")?)?,
            instrument, side, price, qty, reduce_only, terms,
        })
    }
}

fn order_path(product: Product) -> Result<&'static str> {
    match product {
        Product::Spot => Ok("/api/v3/order"),
        Product::Perpetual => Ok("/fapi/v1/order"),
        Product::PredictionClaim => Err(invalid("unsupported Binance product")),
    }
}

// Spot replaces the original client ID on cancellation. Generate a known replacement
// before sending, so even a lost DELETE reply can be reconciled by a signed lookup.
fn spot_cancel_id(original: &ClientOrderId) -> String {
    let digest =
        myrmeon_core::ids::Digest::of(format!("myrmeon:binance:cancel:{}", original.as_str()).as_bytes());
    format!("cx{}", &digest.hex()[..30])
}

/// Pure request codec. Constructing or signing an operation never opens a connection.
pub struct RequestSpec {
    pub method: Method,
    pub path: &'static str,
    fields: Vec<(&'static str, String)>,
}

impl RequestSpec {
    fn place(product: Product, order: &NativeOrder) -> Result<Self> {
        let terms = &order.terms;
        terms.validate_at_send(product, order)?;
        if terms.list_kind().is_some() {
            return order_list::place(order);
        }
        let mut fields = vec![
            ("symbol", order.instrument.as_str().into()),
            ("side", order.side.as_str().into()),
        ];
        if terms.approved.quote_order_qty.is_none() && !terms.close_position() {
            fields.push(("quantity", order.qty.to_canonical()));
        }
        fields.extend(terms.fields.iter().cloned());
        if terms.priced {
            fields.push(("price", order.price.to_canonical()));
        }
        fields.push((if terms.algo { "clientAlgoId" } else { "newClientOrderId" }, order.client.as_str().into()));
        match product {
            Product::Spot => fields.push(("newOrderRespType", "FULL".into())),
            Product::Perpetual => {
                fields.push(("positionSide", terms.position_side.as_str().into()));
                if terms.close_position() {
                    fields.push(("closePosition", "true".into()));
                } else if terms.position_side == PositionSide::Both {
                    fields.push(("reduceOnly", order.reduce_only.to_string()));
                }
                fields.push(("newOrderRespType", if terms.algo { "ACK" } else { "RESULT" }.into()));
            }
            Product::PredictionClaim => return Err(invalid("unsupported Binance product")),
        }
        if terms.algo {
            fields.push(("algoType", "CONDITIONAL".into()));
        }
        Ok(Self { method: Method::POST, path: terms.place_path(product)?, fields })
    }

    fn algo(method: Method, client: &ClientOrderId) -> Self {
        Self { method, path: ALGO_PATH, fields: vec![("clientAlgoId", client.as_str().into())] }
    }

    fn by_id(product: Product, method: Method, symbol: &InstrumentId, native_id: i64) -> Result<Self> {
        Ok(Self {
            method,
            path: order_path(product)?,
            fields: vec![("symbol", symbol.as_str().into()), ("orderId", native_id.to_string())],
        })
    }

    fn by_client(
        product: Product,
        method: Method,
        symbol: &InstrumentId,
        client: &ClientOrderId,
    ) -> Result<Self> {
        Ok(Self {
            method,
            path: order_path(product)?,
            fields: vec![
                ("symbol", symbol.as_str().into()),
                ("origClientOrderId", client.as_str().into()),
            ],
        })
    }

    /// Sending this DELETE requires the owning Core's cancellation and the Gateway first-write gate.
    pub fn cancel(product: Product, symbol: &InstrumentId, client: &ClientOrderId) -> Result<Self> {
        let mut request = Self::by_client(product, Method::DELETE, symbol, client)?;
        if product == Product::Spot {
            request
                .fields
                .push(("newClientOrderId", spot_cancel_id(client)));
        }
        Ok(request)
    }

    fn trades(product: Product, symbol: &InstrumentId, order_id: i64, from_id: i64) -> Result<Self> {
        Ok(Self {
            method: Method::GET,
            path: match product {
                Product::Spot => "/api/v3/myTrades",
                Product::Perpetual => "/fapi/v1/userTrades",
                Product::PredictionClaim => return Err(invalid("unsupported Binance product")),
            },
            fields: vec![
                ("symbol", symbol.as_str().into()),
                ("orderId", order_id.to_string()),
                ("fromId", from_id.to_string()),
                ("limit", "1000".into()),
            ],
        })
    }

    fn allocations(symbol: &InstrumentId, order_id: i64, cursor: Option<i64>) -> Self {
        let mut fields = vec![("symbol", symbol.as_str().into()), ("orderId", order_id.to_string()), ("limit", "1000".into())];
        if let Some(cursor) = cursor {
            fields.push(("fromAllocationId", cursor.to_string()));
        }
        Self { method: Method::GET, path: "/api/v3/myAllocations", fields }
    }

    pub fn signed_query(&self, secret: &[u8], timestamp_ms: i64, recv_window_ms: i64) -> String {
        const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'.')
            .remove(b'_')
            .remove(b'~');
        let mut parts: Vec<_> = self
            .fields
            .iter()
            .map(|(k, v)| format!("{k}={}", utf8_percent_encode(v, ESCAPE)))
            .collect();
        parts.push(format!("recvWindow={recv_window_ms}"));
        parts.push(format!("timestamp={timestamp_ms}"));
        let payload = parts.join("&");
        let signature = sign(secret, payload.as_bytes());
        format!("{payload}&signature={signature}")
    }
}

fn sign(secret: &[u8], bytes: &[u8]) -> String {
    myrmeon_core::sha256::hex(&myrmeon_core::hmac_sha256(secret, bytes))
}

#[derive(Debug, PartialEq)]
pub enum CancelResponse {
    Canceled {
        native_order_id: i64,
        cumulative: Qty,
    },
    Pending {
        native_order_id: i64,
        cumulative: Qty,
    },
    Unknown,
}

/// A cancel error or an uncorrelated reply never means the order itself was canceled.
pub fn cancellation_response(
    product: Product,
    status: u16,
    body: &Json,
    symbol: &InstrumentId,
    client: &ClientOrderId,
) -> CancelResponse {
    let key = match product {
        Product::Spot => "origClientOrderId",
        Product::Perpetual => "clientOrderId",
        Product::PredictionClaim => return CancelResponse::Unknown,
    };
    if !(200..300).contains(&status)
        || body.str_field("symbol").ok() != Some(symbol.as_str())
        || body.str_field(key).ok() != Some(client.as_str())
        || (product == Product::Spot
            && body.str_field("clientOrderId").ok() != Some(spot_cancel_id(client).as_str()))
    {
        return CancelResponse::Unknown;
    }
    let (Ok(native_order_id), Ok(cumulative)) = (
        body.int_field("orderId"),
        body.str_field("executedQty").and_then(Qty::parse),
    ) else {
        return CancelResponse::Unknown;
    };
    if native_order_id < 0 {
        return CancelResponse::Unknown;
    }
    match body.str_field("status") {
        Ok("CANCELED") => CancelResponse::Canceled {
            native_order_id,
            cumulative,
        },
        Ok("PENDING_CANCEL") => CancelResponse::Pending {
            native_order_id,
            cumulative,
        },
        _ => CancelResponse::Unknown,
    }
}

type Sink = Arc<dyn Fn(VenueAdapterEvent) -> bool + Send + Sync>;

struct Client {
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    receipt_writer: bool,
    credential: Option<Lease>,
    http: Http,
    portfolio_http: Option<Http>,
    scope: Scope,
    key: Zeroizing<String>,
    secret: Zeroizing<String>,
    recv_window: i64,
    monitor_capacity: usize,
    active_monitors: AtomicUsize,
    stopping: AtomicBool,
    pause_until: Mutex<Instant>,
    sink: Sink,
}

struct MonitorPermit(Arc<Client>);

// Only called after the placement response passed Tracker checks. An ACK
// without full native terms, a list leg or a signed GET is insufficient.
#[cfg(feature = "client-range-fixtures")]
fn mark_controlled_placement(scope: &Scope, body: &Json, reports: &mut [myrmeon_core::event::VenueReport]) {
    let [ack] = reports else { return };
    if scope.live || scope.product != Product::Spot
        || ack.time.ticks_ns <= 0
        || ack.kind != Kind::Accepted || ack.provenance != "binance:order"
        || body.str_field("status") != Ok("NEW") || body.str_field("type") != Ok("LIMIT")
        || body.str_field("timeInForce") != Ok("GTC") || body.int_field("orderListId") != Ok(-1)
        || body.int_field("orderId").ok().is_none_or(|id| id <= 0 || id.to_string() != ack.venue_order_id)
        || body.int_field("transactTime").ok().and_then(|v| v.checked_mul(1_000_000)) != Some(ack.time.ticks_ns)
        || body.get("origClientOrderId").is_some() || body.get("cumQty").is_some()
        || body.get("code").is_some() || body.get("cumQuote").is_some()
        || body.get("cumulativeQuoteQty").is_some()
        || body.get("cummulativeQuoteQty").is_some_and(|v| v.as_str().and_then(|s| Cash::parse(s).ok()) != Some(Cash::ZERO))
        || body.get("fills").is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
    {
        return;
    }
    ack.provenance = myrmeon_core::oms::CONTROLLED_SPOT_PLACEMENT.into();
}

impl Drop for MonitorPermit {
    fn drop(&mut self) {
        self.0.active_monitors.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Client {
    // A closed local peer has its own complete writer history. Query that
    // authority once at adoption, never derive a bound from visible orders.
    fn local_client_bound(&self, account: &str, namespace: &str) -> Result<Json> {
        if self.scope.live || self.credential.is_some()
            || !matches!(self.http.target, wire::Target::Controlled(addr) if addr.ip().is_loopback())
        {
            return Err(invalid("local client history required"));
        }
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| invalid("client history challenge unavailable"))?;
        let challenge = myrmeon_core::ids::Digest::of(&nonce).hex();
        let row = self.read_query(RequestSpec {
            method: Method::GET,
            path: "/myrmeon/local/client-bound",
            fields: vec![("account", account.into()), ("namespace", namespace.into()),
                         ("challenge", challenge.clone())],
        })?;
        if row.str_field("challenge")? != challenge {
            return Err(invalid("stale client history"));
        }
        Ok(row)
    }

    fn reserve_monitor(self: &Arc<Self>) -> io::Result<MonitorPermit> {
        crate::reconciliation::reserve(&self.active_monitors, self.monitor_capacity, false)?;
        Ok(MonitorPermit(Arc::clone(self)))
    }

    fn start(&self, spec: &RequestSpec, first: Option<&mut FirstWrite<'_>>) -> io::Result<Pending> {
        self.start_on(&self.http, spec, first)
    }

    fn start_on(&self, http: &Http, spec: &RequestSpec, first: Option<&mut FirstWrite<'_>>) -> io::Result<Pending> {
        if self.paused() {
            return Err(io::Error::other("Binance retry-after in effect"));
        }
        let session = match (first.is_some(), &spec.method) {
            (true, &Method::POST) => http.connect_order()?,
            (true, _) => http.connect()?,
            (false, _) => http.connect_read()?,
        };
        if self.paused() { return Err(io::Error::other("Binance retry-after in effect")); }
        let timestamp = jsonutil::now_ns() / 1_000_000;
        let query =
            Zeroizing::new(spec.signed_query(self.secret.as_bytes(), timestamp, self.recv_window));
        http.send(
            session,
            spec.method.clone(),
            spec.path,
            &query,
            &self.key,
            first,
        )
    }

    fn paused(&self) -> bool {
        self.pause_until
            .lock()
            .map(|end| *end > Instant::now())
            .unwrap_or(true)
    }

    fn rate_response(&self, r: &Response) {
        if matches!(r.status, 418 | 429) {
            let delay = r.retry_after.unwrap_or(Duration::from_secs(60));
            if let Ok(mut slot) = self.pause_until.lock() {
                if let Some(until) = Instant::now().checked_add(delay) {
                    *slot = (*slot).max(until);
                }
            }
        }
    }

    fn strict_spot_query(&self, request: RequestSpec) -> Result<Json> {
        if request.method != Method::GET || self.scope.product != Product::Spot {
            return Err(invalid("Spot history requires a read-only Spot request"));
        }
        let response = self.start(&request, None).and_then(Pending::read_native_spot_history)
            .map_err(|_| invalid("native Spot history unavailable"))?;
        self.rate_response(&response);
        if response.status != 200 {
            return Err(invalid("incomplete Spot history response"));
        }
        Ok(response.body)
    }

    fn query_response(&self, request: RequestSpec) -> Result<Response> {
        let order = request.method == Method::GET
            && matches!(request.path, "/api/v3/order" | "/fapi/v1/order" | ALGO_PATH);
        let response = self
            .start(&request, None)
            .and_then(if order { Pending::read_binance_order } else { Pending::read })
            .map_err(|_| invalid("native query transport"))?;
        self.rate_response(&response);
        Ok(response)
    }

    fn read_query(&self, request: RequestSpec) -> Result<Json> {
        let response = self.query_response(request)?;
        if !(200..300).contains(&response.status) {
            return Err(invalid("native status or trade query unresolved"));
        }
        Ok(response.body)
    }

    fn cancel_algo(&self, tracked: &mut Tracker, first: &mut FirstWrite<'_>) -> io::Result<()> {
        let parent = self.read_query(RequestSpec::algo(Method::GET, &tracked.order.client)).map_err(io::Error::other)?;
        let (algo, child) = tracked.cancel_link(&self.scope, &parent).map_err(io::Error::other)?;
        let uncertain = || io::Error::other("Binance conditional cancel unresolved; order reconciliation remains active");
        if let Some(child) = child {
            return self.cancel_algo_child(tracked, child, first);
        }
        let response = self.start(&RequestSpec::algo(Method::DELETE, &tracked.order.client), Some(first))?.read()?;
        self.rate_response(&response);
        if (200..300).contains(&response.status)
            && response.body.int_field("algoId") == Ok(algo)
            && response.body.str_field("clientAlgoId") == Ok(tracked.order.client.as_str())
            && (response.body.str_field("code") == Ok("200") || response.body.int_field("code") == Ok(200))
        {
            return Ok(());
        }
        // A definitive rejection can race activation. The existing CancelIntent
        // owns the same logical order and the writer reruns its fence on every byte.
        // Ambiguous failures never start a second DELETE.
        if !(400..500).contains(&response.status) || !matches!(response.body.int_field("code"), Ok(-2011 | -2013)) {
            return Err(uncertain());
        }
        let fresh = self.read_query(RequestSpec::algo(Method::GET, &tracked.order.client)).map_err(io::Error::other)?;
        let (fresh_algo, child) = tracked.cancel_link(&self.scope, &fresh).map_err(io::Error::other)?;
        if fresh_algo != algo {
            return Err(uncertain());
        }
        let child = child.ok_or_else(uncertain)?;
        self.cancel_algo_child(tracked, child, first)
    }

    fn cancel_algo_child(&self, tracked: &mut Tracker, child: i64, first: &mut FirstWrite<'_>) -> io::Result<()> {
        let uncertain = || io::Error::other("Binance matching engine cancel unresolved; order reconciliation remains active");
        let read = RequestSpec::by_id(Product::Perpetual, Method::GET, &tracked.order.instrument, child).map_err(io::Error::other)?;
        let current = self.read_query(read).map_err(io::Error::other)?;
        let client = ClientOrderId::from_encoded(current.str_field("clientOrderId").map_err(io::Error::other)?).map_err(io::Error::other)?;
        if tracked.native_id != Some(child) {
            return Err(uncertain());
        }
        tracked.order_query_response(&self.scope, &current, &mut Vec::new()).map_err(io::Error::other)?;
        if !matches!(current.str_field("status"), Ok("NEW" | "PARTIALLY_FILLED"))
            || tracked.effective_quantity().is_none_or(|qty| qty <= tracked.cumulative)
        {
            return Err(uncertain());
        }
        let write = RequestSpec::by_id(Product::Perpetual, Method::DELETE, &tracked.order.instrument, child).map_err(io::Error::other)?;
        let response = self.start(&write, Some(first))?.read()?;
        self.rate_response(&response);
        let side = tracked.order.terms.position_side;
        if side != PositionSide::Both && response.body.str_field("positionSide") != Ok(side.as_str()) {
            return Err(uncertain());
        }
        match cancellation_response(Product::Perpetual, response.status, &response.body, &tracked.order.instrument, &client) {
            CancelResponse::Canceled { native_order_id, cumulative } | CancelResponse::Pending { native_order_id, cumulative }
                if native_order_id == child && tracked.effective_quantity().is_some_and(|qty| cumulative <= qty)
                    && cumulative >= tracked.cumulative => Ok(()),
            _ => Err(uncertain()),
        }
    }

    fn verify_close_anchor(&self, order: &NativeOrder) -> Result<()> {
        let body = self.read_query(RequestSpec {
            method: Method::GET,
            path: "/fapi/v3/positionRisk",
            fields: vec![("symbol", order.instrument.as_str().into())],
        })?;
        let rows = body.as_array().ok_or_else(|| invalid("invalid Binance close position snapshot"))?;
        let mut axis = rows.iter().filter(|row| {
            row.str_field("symbol") == Ok(order.instrument.as_str())
                && row.str_field("positionSide") == Ok(order.terms.position_side.as_str())
        });
        let row = axis.next().ok_or_else(|| invalid("approved Binance close axis no longer exists"))?;
        if axis.next().is_some() {
            return Err(invalid("ambiguous Binance close position axis"));
        }
        // `positionAmt` is signed: negative is a short. This is a net-position comparison,
        // so it uses `Cash` (the signed accounting type) rather than the unsigned quantity.
        let amount = Cash::parse(reports::decimal(row, "positionAmt")?)?;
        let magnitude = Cash::from(order.qty);
        let expected = if order.side == Side::Sell {
            magnitude
        } else {
            magnitude.checked_neg()?
        };
        if amount != expected {
            return Err(invalid("Binance signed position differs from the approved close anchor"));
        }
        Ok(())
    }

    fn poll(
        &self,
        tracked: &mut Tracker,
        reports: &mut Vec<myrmeon_core::event::VenueReport>,
    ) -> Result<()> {
        let p = self.scope.product;
        if tracked.order.terms.list_kind().is_some() {
            return self.poll_order_list(tracked, reports);
        }
        if !tracked.terminal && tracked.order.terms.algo && tracked.native_id.is_none() {
            let parent = self.read_query(RequestSpec::algo(Method::GET, &tracked.order.client))?;
            tracked.algo_response(&self.scope, &parent, reports, true)?;
        }
        if !tracked.terminal && (!tracked.order.terms.algo || tracked.native_id.is_some()) {
            let spec = match tracked.native_id {
                Some(id) => RequestSpec::by_id(p, Method::GET, &tracked.order.instrument, id)?,
                None => RequestSpec::by_client(p, Method::GET, &tracked.order.instrument, &tracked.order.client)?,
            };
            let response = self.query_response(spec)?;
            let body = if (200..300).contains(&response.status) {
                response.body
            } else if p == Product::Spot
                && tracked.native_id.is_none()
                && response.body.int_field("code") == Ok(-2013)
            {
                let alias = ClientOrderId::from_encoded(spot_cancel_id(&tracked.order.client))?;
                let by_alias = self.read_query(RequestSpec::by_client(
                    p,
                    Method::GET,
                    &tracked.order.instrument,
                    &alias,
                )?)?;
                if by_alias.get("status").and_then(Json::as_str) == Some("REJECTED") {
                    return Err(invalid("cancel alias cannot prove rejection of the original order"));
                }
                by_alias
            } else {
                return Err(invalid("native order query unresolved"));
            };
            tracked.order_query_response(&self.scope, &body, reports)?;
        }
        // Yield after one page. A bad/expired cursor is discarded before I/O.
        // A restart or short last page rescans by native fill identity.
        if tracked.needs_trade_page() {
            let native=tracked.native_id.ok_or_else(|| invalid("order has no native identity"))?;
            if tracked.order.terms.approved.sor==Some(true) && !tracked.allocation_scan_done {
                let cursor=tracked.allocation_cursor.take();
                let page=self.read_query(RequestSpec::allocations(&tracked.order.instrument,native,cursor))?;
                let next=tracked.allocation_page(&self.scope,&page,reports)?;
                tracked.allocation_cursor=next.filter(|n|cursor.is_none_or(|c|*n>c));
                tracked.allocation_scan_done=next.is_none() && tracked.needs_trade_page();
            }else{
                let cursor=tracked.trade_cursor.take().unwrap_or(0);
                let page=self.read_query(RequestSpec::trades(p,&tracked.order.instrument,native,cursor)?)?;
                let next=tracked.trade_page(&self.scope,&page,reports)?;
                tracked.trade_cursor=next.filter(|n|*n>cursor);
                if tracked.trade_cursor.is_none(){ tracked.allocation_scan_done=false; }
            }
        }
        if !tracked.needs_trade_page(){
            tracked.trade_cursor=None;
            tracked.allocation_cursor=None;
            tracked.allocation_scan_done=false;
        }
        Ok(())
    }

    fn schedule(pool: &crate::reconciliation::Scheduler, permit: MonitorPermit,
        mut tracked: Tracker, mut pending: Option<Pending>, mut reply: Option<crate::reconciliation::ResponseSlot>,
        mut initial_spot_read: Option<Box<recovery::InitialSpotRead>>,
        observer: Option<(myrmeon_core::ids::LogicalOrderId, crate::recovery::PartialObserver)>) {
        let mut observed_partial = Qty::ZERO;
        let restored = reply.is_none();
        let mut first = !restored;
        let mut interrupted = None;
        let mut withheld: Option<Box<myrmeon_core::event::VenueReport>> = None;
        let mut delay = Duration::from_millis(150);
        pool.submit_monitor(restored, Some(tracked.order.client.as_str().to_owned()), move || {
            let client = &permit.0;
            if client.stopping.load(Ordering::Acquire) { return None; }
            // A refused singleton has no delivered prefix. Keep its original
            // identity and timestamp in this monitor, with no order retry.
            if let Some(report) = withheld.take() {
                if !(client.sink)(VenueAdapterEvent::Reports(vec![(*report).clone()])) {
                    withheld = Some(report);
                    return Some(delay);
                }
                return (report.kind != Kind::Rejected).then_some(delay);
            }
            let mut reports = Vec::new();
            let mut uncertain = true;
            let initial = std::mem::take(&mut first);
            if initial {
                #[cfg(feature = "client-range-fixtures")]
                let controlled_origin = client.credential.is_none();
                #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                let controlled_origin = controlled_origin || client.receipt_writer;
                #[cfg(all(test, feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                let controlled_origin = controlled_origin || tests::rv1_placement_peer::verified_fixture_writer(&client);
                #[cfg(feature = "client-range-fixtures")]
                let controlled = controlled_origin && !client.scope.live
                    && client.scope.product == Product::Spot && tracked.order.terms.list_kind().is_none()
                    && tracked.order.terms.approved.order_type == "LIMIT"
                    && tracked.order.terms.approved.time_in_force.as_deref() == Some("GTC");
                let result = pending.take().map(|p| {
                    #[cfg(feature = "client-range-fixtures")]
                    if controlled {
                        return p.read_controlled_spot_placement();
                    }
                    if tracked.order.terms.list_kind().is_none() {
                        p.read_binance_order()
                    } else {
                        p.read()
                    }
                });
                drop(reply.take());
                if let Some(Ok(response)) = result {
                    client.rate_response(&response);
                    if (200..300).contains(&response.status) {
                        uncertain = tracked
                            .order_response(&client.scope, &response.body, &mut reports)
                            .is_err();
                        #[cfg(feature = "client-range-fixtures")]
                        if controlled && !uncertain && !response.reused {
                            mark_controlled_placement(&client.scope, &response.body, &mut reports);
                        }
                    } else if !response.reused && (400..500).contains(&response.status)
                        && !matches!(response.status, 408 | 418 | 429)
                        && response.body.as_object().is_some_and(|fields| fields.len() == 2)
                        && response.body.get("msg").and_then(Json::as_str).is_some_and(|s| !s.is_empty()) {
                        // An error code alone cannot bind a late response on
                        // a reused connection to the current client ID.
                        let code = response.body.int_field("code").unwrap_or(0);
                        // Duplicate client ID, timeout, generic engine errors and rate limits
                        // cannot prove execution did not happen. Query them by the original ID.
                        if let Some(reason) = reports::rejection_reason(client.scope.product, code, &response.body) {
                            reports.push(tracked.report(
                                &client.scope,
                                Kind::Rejected,
                                jsonutil::now_ns(),
                                &format!("binance:reject:{code}:{reason}"),
                            ));
                            uncertain = false;
                        }
                    }
                }
            } else {
                if client.paused() { return Some(delay); }
                if let Some(read) = &mut initial_spot_read {
                    match read.poll(client, &mut tracked) {
                        Ok(None) => return Some(Duration::ZERO),
                        Ok(Some(verified)) => {
                            reports = verified;
                            initial_spot_read = None;
                            uncertain = false;
                        }
                        Err(_) => {
                            if read.reset(&client.scope, &mut tracked).is_err() {
                                (client.sink)(VenueAdapterEvent::Error {
                                    code: "BINANCE_RECOVERY_PENDING".into(),
                                    detail: tracked.order.client.as_str().to_owned(),
                                });
                                return None;
                            }
                        }
                    }
                } else if tracked.partial_spot_interrupted(&client.scope) {
                    let read = interrupted.get_or_insert_with(|| reports::InterruptedSpotRead::new(&tracked));
                    match read.poll(client, &mut tracked) {
                        Ok(None) => return Some(Duration::ZERO),
                        Ok(Some(verified)) => {
                            reports = verified;
                            interrupted = None;
                            uncertain = false;
                        }
                        Err(_) => read.reset(),
                    }
                } else {
                    uncertain = client.poll(&mut tracked, &mut reports).is_err();
                }
                if !uncertain { tracked.confirm_recovered_status(&client.scope, &mut reports); }
            }
            tracked.flush_confirmed_reports(&client.scope, &mut reports);
            // An identity ACK from an incomplete poll cannot reopen an
            // UNKNOWN order. Keep real fill/activation evidence and reassert
            // uncertainty when that evidence alone would reopen the order.
            if tracked.unknown_reported && (uncertain || tracked.cumulative != tracked.accounted)
                && !tracked.complete() {
                reports.retain(|r| r.kind != Kind::Accepted ||
                    matches!(r.provenance.as_str(), "binance:close-child" | "binance:query-working-price"));
            }
            let still_unknown = uncertain || (tracked.unknown_reported && tracked.cumulative != tracked.accounted);
            // A terminal exchange status may precede the last trade page.
            // A partial fill or child activation changes the OMS state, so
            // keep the uncertainty fence until all quantities reconcile.
            if still_unknown && !tracked.complete() && (!tracked.unknown_reported ||
                reports.iter().any(|r| matches!(r.kind, Kind::Accepted | Kind::PartiallyFilled))) {
                reports.push(tracked.report(
                    &client.scope,
                    Kind::Unknown,
                    jsonutil::now_ns(),
                    "binance:execution-unknown",
                ));
                tracked.unknown_reported = true;
            }
            let single = reports.len() == 1 && matches!(reports[0].kind, Kind::Rejected | Kind::Unknown);
            if single {
                let report = reports.pop().unwrap();
                if !(client.sink)(VenueAdapterEvent::Reports(vec![report.clone()])) {
                    withheld = Some(Box::new(report));
                    return Some(delay);
                }
                if report.kind == Kind::Rejected { return None; }
            } else if !reports.is_empty() && !(client.sink)(VenueAdapterEvent::Reports(reports)) {
                return None;
            }
            if uncertain || tracked.unknown_reported {
                observed_partial = Qty::ZERO;
            } else if let Some((id, send)) = &observer {
                if tracked.cumulative != observed_partial {
                    if let Some(fills) = tracked.verified_partial_fills(&client.scope) {
                        observed_partial = tracked.cumulative;
                        send(crate::recovery::PartialOpen { id: *id, cumulative: observed_partial, fills });
                    }
                }
            }
            if tracked.complete() || client.stopping.load(Ordering::Acquire) {
                return None;
            }
            // Fetch missing trades immediately once. No placement retry.
            if interrupted.is_none() && !client.paused() && (initial && tracked.needs_trade_page() || tracked.trade_cursor.is_some()
                || tracked.allocation_cursor.is_some() || tracked.allocation_scan_done && !uncertain) {
                return Some(Duration::ZERO);
            }
            let wait = delay;
            delay = (delay * 2).min(Duration::from_secs(10));
            Some(wait)
        });
    }
}

pub struct BinanceTransport {
    staged_symbol: Mutex<Option<(InstrumentId,String,Option<Arc<TradingRules>>)>>,
    primary_symbol: String,
    scheduler: crate::reconciliation::Scheduler,
    client: Arc<Client>,
    capability: String,
}

impl BinanceTransport {
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    pub(crate) fn require_controlled_writer(&self, uid: i64) -> Result<()> {
        if !self.client.receipt_writer || self.client.scope.live || self.client.scope.product != Product::Spot
            || self.client.scope.account.as_str() != "synthetic"
            || !matches!(self.client.http.target, wire::Target::Controlled(addr) if addr.ip().is_loopback()) {
            return Err(invalid("controlled Spot writer required"));
        }
        self.client.credential.as_ref().filter(|lease| lease.can_write)
            .ok_or_else(|| invalid("controlled Spot writer lease required"))?
            .require_scope(&uid.to_string())
    }

    /// Build the authenticated HTTP/scope state shared by the writer transport and
    /// the synchronous, read-only restart evidence collector. This constructor
    /// never submits an order or cancel request; `load_rules` only chooses whether
    /// the trading-rule reads needed by the writer are performed.
    fn connect(
        config: &ServiceConfig,
        native: &NativeConfig,
        sink: Sink,
        recovering: bool,
        load_rules: bool,
    ) -> Result<Arc<Client>> {
        let mut credential = native.credential.as_ref().map(|r| r.load(config)).transpose()?;
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        if config.recovery.as_ref().is_some_and(|r|r.get("controlled_spot_archive_sha256").is_some()) {
            credential.as_mut().ok_or_else(|| invalid("controlled recovery requires a lease"))?.can_write = false;
        }
        let (key, secret) = if let Some(credential) = credential.as_mut() {
            let key = Zeroizing::new(credential.secret("api_key")?.to_owned());
            let secret = Zeroizing::new(credential.secret("hmac_secret")?.to_owned());
            credential.clear_material();
            (key, secret)
        } else {
            let path = native.fixture_credentials.as_deref()
                .ok_or_else(|| invalid("missing controlled fixture credentials"))?;
            let creds = jsonutil::load(path).map_err(|_| invalid("cannot read controlled peer credentials"))?;
            let key = creds.str_field("api_key")?;
            if !key.starts_with("fixture-") {
                return Err(invalid("controlled peer requires a synthetic key"));
            }
            (Zeroizing::new(key.to_owned()), Zeroizing::new(creds.str_field("hmac_secret")?.to_owned()))
        };
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || secret.is_empty()
            || secret.len() > 1024
        {
            return Err(invalid("invalid controlled peer credentials"));
        }
        let scope = Scope { extra: Default::default(),
            live: config.mode == myrmeon_core::ids::Mode::Live,
            perp_hedge_mode: config.perp_hedge_mode,
            venue: VenueId::new(&config.venue_name)?,
            account: AccountId::new(&config.account)?,
            timeline: TimelineId::new(&config.timeline)?,
            product: config.product,
            quote: AssetId::new(&config.quote)?,
            instruments: std::iter::once(&config.instrument)
                .chain(config.spot_instruments.keys())
                .map(InstrumentId::new)
                .collect::<Result<_>>()?,
        };
        let http = match &native.endpoint {
            Endpoint::Official(site) => Http::production(*site, native.timing.timeout).map_err(|_| invalid("official TLS initialization failed"))?,
            Endpoint::Local(address, ca_der) => {
                let mut roots = RootCertStore::empty();
                let ca =
                    std::fs::read(ca_der).map_err(|_| invalid("cannot read controlled peer CA"))?;
                roots
                    .add(CertificateDer::from(ca))
                    .map_err(|_| invalid("invalid controlled peer CA DER"))?;
                let mut tls =
                    ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                        .with_safe_default_protocol_versions()
                        .map_err(|_| invalid("no TLS protocol"))?
                        .with_root_certificates(roots)
                        .with_no_client_auth();
                tls.enable_early_data = false;
                tls.resumption = rustls::client::Resumption::disabled();
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_io()
                    .enable_time()
                    .build()
                    .map_err(|_| invalid("native socket readiness runtime"))?;
                Http {
                    standby: Default::default(), read_slot: Default::default(), write_slot: Default::default(),
                    target: wire::Target::Controlled(*address),
                    timeout: native.timing.timeout,
                    tls: Arc::new(tls),
                    runtime,
                }
            }
        };
        let portfolio_http = if config.opening_book.is_some() && config.product == Product::Perpetual
            && matches!(&native.endpoint, Endpoint::Official(_)) {
            Some(Http::binance_portfolio_read(native.timing.timeout)
                .map_err(|_| invalid("official Binance portfolio TLS initialization failed"))?)
        } else { None };
        let mut client = Client {
                #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                receipt_writer: load_rules && !recovering && credential.is_some()
                    && config.recovery.as_ref().and_then(|r|r.get("controlled_spot_receipts"))
                        .and_then(Json::as_bool) == Some(true),
                credential,
                http,
                portfolio_http,
                scope,
                key,
                secret,
                recv_window: native.timing.recv_window_ms,
                monitor_capacity: crate::reconciliation::capacity(),
                active_monitors: AtomicUsize::new(0),
                stopping: AtomicBool::new(false),
                pause_until: Mutex::new(Instant::now()),
                sink,
        };
        let mut history_identity = None;
        if let Some(credential) = &client.credential {
            let observed = client.verified_account()?;
            credential.confirm(&observed)?;
            if load_rules && credential.can_write && config.product == Product::Spot
                && native.history_target(config.mode)
            {
                let uid = observed.parse::<i64>().map_err(|_| invalid("missing Spot UID"))?;
                let revision = native.credential.as_ref().ok_or_else(|| invalid("missing Spot reference"))?.revision();
                history_identity = Some((uid, revision));
            }
            if load_rules && config.mode == myrmeon_core::ids::Mode::Live && credential.can_write {
                if let Err(reason) = Self::load_trading_rules(&mut client, config) {
                    if !recovering { return Err(reason); }
                    // Delisting or changed account terms can remove trading eligibility.
                    // Keep signed order/trade queries available for outstanding liabilities.
                    if let Some(key) = &mut client.credential { key.can_write = false; }
                    eprintln!("Binance recovery is read-only: {reason}");
                }
            }
        }
        let client = Arc::new(client);
        if load_rules {
            native.check_legacy_writer(config, &client)?;
            if !recovering { recovery::check_unranged_opening(&client, config, native)?; }
        }
        if let Some((uid, revision)) = history_identity {
            *native.history_writer.lock().map_err(|_| invalid("Spot history unavailable"))? =
                Some((Arc::downgrade(&client), uid, revision));
        }
        Ok(client)
    }

    pub fn new(config: &ServiceConfig, native: &NativeConfig, sink: Sink, recovering: bool) -> Result<Arc<Self>> {
        let client = Self::connect(config, native, sink, recovering, true)?;
        let capability = format!(
            "binance-rest|{}|{}|{}|{}",
            client.http.target.label(),
            config.account,
            config.product.as_str(),
            myrmeon_platform::ipc::new_session_token()
        );
        let scheduler = crate::reconciliation::Scheduler::new().map_err(|_| invalid("reconciliation pool"))?;
        if client.scope.live && client.credential.as_ref().is_some_and(|c| c.can_write) {
            precision::schedule(&scheduler, &client);
        }
        Ok(Arc::new(Self {
            staged_symbol: Default::default(),
            client,
            primary_symbol: config.instrument.clone(),
            capability,
            scheduler,
        }))
    }

    fn load_trading_rules(client: &mut Client, config: &ServiceConfig) -> Result<()> {
        let rules = Self::checked_rules(client,config)?;
        let registry = client.scope.extra.get_mut().map_err(|_| invalid("symbol registry unavailable"))?;
        registry.extend(rules.into_iter().map(|(id, rules)| (id, (rules.grid.base_asset.clone(), Some(Arc::new(rules))))));
        Ok(())
    }

    fn checked_rules(client:&Client,config:&ServiceConfig)->Result<BTreeMap<InstrumentId,TradingRules>> {
        let mut rules=BTreeMap::new();
        client.verify_position_mode()?;
        let public = precision::public_agent(client)?;
        let (url, protocol) = precision::endpoint(config.product);
        // Restrict Spot metadata to this account's instruments; derivatives exchangeInfo is market-wide.
        let mut futures = None;
        for (symbol,base) in std::iter::once((&config.instrument,&config.base)).chain(config.spot_instruments.iter().map(|(s,(base,_))|(s,base))) {
            let spot;
            let doc = if config.product == Product::Spot {
                spot = wire::public_document(&public, &format!("{url}?symbol={}",utf8_percent_encode(symbol,NON_ALPHANUMERIC))).map_err(|_|invalid("exchange information unavailable"))?;
                &spot
            } else {
                if futures.is_none() { futures = Some(wire::public_document(&public,url).map_err(|_|invalid("exchange information unavailable"))?); }
                futures.as_ref().expect("just initialized")
            };
            let rule = crate::market_adapter::parse_symbol_rules(protocol,doc,symbol)?;
            if rule.status != "TRADING" || &rule.base_asset != base || rule.quote_asset != config.quote {
                return Err(invalid("exchange instrument differs from approved lane"));
            }
            let row = doc.get("symbols").and_then(Json::as_array)
                .and_then(|rows| rows.iter().find(|row| row.str_field("symbol") == Ok(symbol.as_str())))
                .ok_or_else(|| invalid("missing Binance exchange symbol"))?;
            let options = |value: &Json, key| -> Result<Option<Vec<String>>> {
                value.get(key).map(|items| {
                    items.as_array().ok_or_else(|| invalid("invalid Binance symbol eligibility"))?
                        .iter().map(|item| item.as_str().map(str::to_owned)
                            .ok_or_else(|| invalid("invalid Binance symbol eligibility"))).collect()
                }).transpose()
            };
            let spot = config.product == Product::Spot;
            if spot && !row.bool_field("isSpotTradingAllowed")? {
                return Err(invalid("exchange symbol is not eligible for Spot trading"));
            }
            let spot_sor = spot && doc.get("sors").and_then(Json::as_array).is_some_and(|sors| {
                sors.iter().any(|route| route.get("symbols").and_then(Json::as_array).is_some_and(|symbols| {
                    symbols.iter().any(|item| item.as_str() == Some(symbol.as_str()))
                }))
            });
            let mut checked = TradingRules {
                precision: None,
                grid: rule,
                order_types: options(row, "orderTypes")?.ok_or_else(|| invalid("missing Binance symbol order types"))?,
                time_in_force: options(row, "timeInForce")?,
                stp_modes: options(row, "allowedSelfTradePreventionModes")?,
                spot_iceberg: spot && row.bool_field("icebergAllowed")? ,
                spot_trailing: spot && row.bool_field("allowTrailingStop")?,
                maker_fee_supported: false,
                rpi_fee_supported: false,
                market_quote_limit_supported: spot && row.config_bool("marketQuoteNotionalLimitAllowed")?.unwrap_or(false),
                limit_quote_limit_supported: spot && row.config_bool("limitQuoteNotionalLimitAllowed")?.unwrap_or(false),
                spot_oco: spot && row.config_bool("ocoAllowed")?.unwrap_or(false),
                spot_oto: spot && row.config_bool("otoAllowed")?.unwrap_or(false),
                quote_qty_market_allowed: spot && row.config_bool("quoteOrderQtyMarketAllowed")?.unwrap_or(false),
                spot_sor,
                spot_peg: spot && row.config_bool("pegInstructionsAllowed")?.unwrap_or(false),
            };
            checked.update_precision(row);
            if let Some(Err(reason)) = &checked.precision { eprintln!("{reason}"); }
            rules.insert(InstrumentId::new(symbol)?, checked);
        }
        account::risk_settings(client,config,&mut rules)?;
        Ok(rules)
    }

    pub(crate) fn stage_symbol(&self,c:&ServiceConfig,id:&InstrumentId,base:&str)->Result<()> {
        if self.client.scope.includes(id) {return Ok(())}
        let mut candidate=c.clone();
        candidate.instrument=id.as_str().to_owned();
        candidate.base=base.to_owned();
        candidate.spot_instruments.clear();
        if c.product==Product::Perpetual {
            account::verify_capital_usdm_scope(&self.client,&candidate)
                .map_err(|_|invalid("unverified dynamic USD-M wallet terms"))?;
        } else { self.check_discount(id)?; }
        let rule=if self.client.scope.live {
            Some(Arc::new(Self::checked_rules(&self.client,&candidate)?.remove(id)
                .ok_or_else(||invalid("missing dynamic symbol rules"))?))
        } else { None };
        *self.staged_symbol.lock().map_err(|_|invalid("symbol staging"))?=Some((id.clone(),base.to_owned(),rule));
        Ok(())
    }

    pub(crate) fn publish_symbol(&self,id:&InstrumentId)->Result<()> {
        if self.client.scope.includes(id){return Ok(())}
        let (_,base,rule)=self.staged_symbol.lock().map_err(|_|invalid("symbol staging"))?.take()
            .filter(|(key,_,_)|key==id).ok_or_else(||invalid("missing checked symbol"))?;
        self.client.scope.extra.write().map_err(|_|invalid("symbol publication"))?.insert(id.clone(),(base,rule));
        Ok(())
    }

    pub(crate) fn verify_live_opening(&self, config: &ServiceConfig) -> Result<()> {
        account::verify_opening(config.product, &config.balances, |spec| self.client.read_query(spec))
    }

    pub(crate) fn verify_capital_spot_fee_scope(&self) -> Result<()> {
        if self.client.scope.product != Product::Spot {
            return Err(invalid("capital Spot fee proof requires a Spot account"));
        }
        for instrument in &self.client.scope.symbols()? { self.check_discount(instrument)?; }
        Ok(())
    }

    fn check_discount(&self, instrument: &InstrumentId) -> Result<()> {
        let commission = self.client.read_query(Self::commission_request(instrument))?;
        Self::check_commission(instrument, &commission)
    }

    fn commission_request(instrument: &InstrumentId) -> RequestSpec {
        RequestSpec {
            method: Method::GET,
            path: "/api/v3/account/commission",
            fields: vec![("symbol", instrument.as_str().to_owned())],
        }
    }

    fn check_commission(instrument: &InstrumentId, commission: &Json) -> Result<()> {
        if commission.str_field("symbol")? != instrument.as_str() {
            return Err(invalid("capital Spot commission symbol mismatch"));
        }
        let discount = commission.get("discount").ok_or_else(|| invalid("Spot fee debit asset unavailable"))?;
        let enabled_for_account = discount.bool_field("enabledForAccount")?;
        let enabled_for_symbol = discount.bool_field("enabledForSymbol")?;
        if enabled_for_account && enabled_for_symbol {
            return Err(invalid("capital Spot fees may debit third-asset capital"));
        }
        Ok(())
    }

    /// Establish the account's standard FAPI settlement route with the same
    /// authenticated account binding as the writer. The operator grant separately
    /// accepts all liability within that one USD-M wallet.
    pub(crate) fn verify_capital_usdm_scope(&self, config: &ServiceConfig) -> std::result::Result<(), CapitalWalletEvidenceError> {
        account::verify_capital_usdm_scope(&self.client, config)
    }

    pub(crate) fn capital_usdm_funding(&self, from: u64, through: u64) -> Result<Json> {
        account::capital_funding_window(&self.client, &self.primary_symbol, from, through)
    }

    pub(crate) fn bind_live_origin(&self, fresh: bool, opening: myrmeon_core::ids::Digest) -> Result<()> {
        self.client.credential.as_ref().ok_or_else(||invalid("missing LIVE account"))?.bind_live_origin(fresh, opening)
    }

    /// Registration gets its own signed reads after the read-only recovery
    /// client releases its lease. No POST or order permission is obtained here.
    pub(crate) fn native_client_bound(
        &self, config: &ServiceConfig, core: &myrmeon_core::core::EconomicCore,
    ) -> Result<Json> {
        recovery::client_bound(&self.client, config, core)
    }

    pub(crate) fn credentials_allow_writes(&self) -> bool {
        self.client.credential.as_ref().is_none_or(|key| key.can_write)
    }

    #[cfg(test)]
    pub(crate) fn resume_observations(
        &self,
        core: &myrmeon_core::core::EconomicCore,
        startup_conflicts: &BTreeSet<String>,
    ) -> Result<()> {
        self.resume_with_constraints(core, startup_conflicts, StartupConstraints::default())
    }

    pub(crate) fn resume_with_constraints(
        &self,
        core: &myrmeon_core::core::EconomicCore,
        startup_conflicts: &BTreeSet<String>,
        startup: StartupConstraints,
    ) -> Result<()> {
        self.resume_reviewed(core, startup_conflicts, startup, None)
    }

    pub(crate) fn resume_reviewed(
        &self,
        core: &myrmeon_core::core::EconomicCore,
        startup_conflicts: &BTreeSet<String>,
        mut startup: StartupConstraints,
        observer: Option<crate::recovery::PartialObserver>,
    ) -> Result<()> {
        for order in recovery::recovery_orders(core) {
            // Only a fresh recovery batch can disambiguate competing bindings.
            // An individual poll must never choose the first responding claimant.
            if startup_conflicts.contains(order.client_order_id.as_str()) {
                continue;
            }
            let Ok(mut tracked) = recovery::recovery_tracker(&self.client.scope, order) else {
                // A malformed binding requires correction. Keep its startup
                // issue visible and resume every other read-only monitor.
                (self.client.sink)(VenueAdapterEvent::Error {
                    code: "BINANCE_RECOVERY_PENDING".into(),
                    detail: order.client_order_id.as_str().to_owned(),
                });
                continue;
            };
            tracked.unknown_reported = order.state == myrmeon_core::oms::OrderState::Unknown;
            tracked.constrain_resumed_rejection(order);
            let mut initial_spot_read = recovery::InitialSpotRead::for_order(order, &tracked);
            if startup.apply(&self.client.scope, order, &mut tracked, initial_spot_read.as_deref_mut()).is_err() {
                (self.client.sink)(VenueAdapterEvent::Error {
                    code: "BINANCE_RECOVERY_PENDING".into(),
                    detail: order.client_order_id.as_str().to_owned(),
                });
                continue;
            }
            crate::reconciliation::reserve(&self.client.active_monitors, self.client.monitor_capacity, true)
                .map_err(|_| invalid("Binance recovery counter overflow"))?;
            let permit = MonitorPermit(self.client.clone());
            Client::schedule(&self.scheduler, permit, tracked, None, None, initial_spot_read,
                observer.clone().map(|send| (order.id, send)));
        }
        Ok(())
    }
}

impl VenueTransport for BinanceTransport {
    fn drain_reports(&self) -> std::io::Result<Vec<String>> {
        self.scheduler.drain_reports()
    }

    fn send_cancel(
        &self,
        intent: &myrmeon_core::cancel::CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> io::Result<()> {
        if !self.credentials_allow_writes() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let target = intent.target();
        let scope = &self.client.scope;
        if intent.account() != &scope.account
            || target.venue != scope.venue
            || target.product != scope.product
            || !scope.includes(&target.instrument)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let terms = OrderTerms::new(scope.product, target.side, target.perp_options.reduce_only, target.native_order.clone())
            .map_err(io::Error::other)?;
        terms.validate_position_mode(scope.perp_hedge_mode, target.side, target.perp_options.reduce_only).map_err(io::Error::other)?;
        terms.validate_close_binding(scope.product, target.perp_options.reduce_only, target.perp_options.close_only).map_err(io::Error::other)?;
        if terms.algo || terms.list_kind().is_some() {
            let mut tracked = Tracker::new(NativeOrder {
                instrument: target.instrument.clone(), client: target.client_order_id.clone(),
                side: target.side, price: target.price, qty: target.qty,
                reduce_only: target.perp_options.reduce_only, terms,
            });
            if let Some(id) = intent.native_order_id() {
                tracked.restore_identity(id).map_err(io::Error::other)?;
            }
            return if tracked.order.terms.list_kind().is_some() {
                self.client.cancel_order_list(&tracked, first)
            } else {
                tracked.bind_algo_cancel(intent.execution()).map_err(io::Error::other)?;
                self.client.cancel_algo(&mut tracked, first)
            };
        }
        let fixed_quantity = terms.approved.quote_order_qty.is_none();
        let spec = RequestSpec::cancel(scope.product, &target.instrument, &target.client_order_id).map_err(io::Error::other)?;
        let response = self.client.start(&spec, Some(first))?.read()?;
        self.client.rate_response(&response);
        if terms.position_side != PositionSide::Both && response.body.str_field("positionSide") != Ok(terms.position_side.as_str()) {
            return Err(io::Error::other("Binance hedge cancel response position side mismatch"));
        }
        // The original monitor continues its authoritative GET /order and trade queries.
        // DELETE replies describe the cancellation attempt and never settle the original order.
        match cancellation_response(
            scope.product,
            response.status,
            &response.body,
            &target.instrument,
            &target.client_order_id,
        ) {
            CancelResponse::Canceled {
                native_order_id,
                cumulative,
            }
            | CancelResponse::Pending {
                native_order_id,
                cumulative,
            } if (!fixed_quantity || cumulative <= target.qty)
                && intent
                    .native_order_id()
                    .is_none_or(|known| known == native_order_id.to_string()) =>
            {
                Ok(())
            }
            _ => Err(io::Error::other(
                "Binance cancel outcome unknown; order reconciliation remains active",
            )),
        }
    }

    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> io::Result<()> {
        if !self.credentials_allow_writes() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let order = NativeOrder::parse(message, &self.client.scope)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let rule = self.client.scope.extra.read().map_err(|_|io::ErrorKind::PermissionDenied)?
            .get(&order.instrument).and_then(|(_, rule)| rule.clone());
        if let Some(rule) = rule {
            rule.validate(&order).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        } else if self.client.scope.live {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let spec = RequestSpec::place(self.client.scope.product, &order).map_err(io::Error::other)?;
        // An accepted terminal cumulative may still need individual trades when its OMS
        // order is already closed. Reserve reconciliation capacity before any order bytes.
        let permit = self.client.reserve_monitor()?;
        if order.terms.close_position() {
            self.client.http.overlap_order_handshake();
            self.client.verify_close_anchor(&order).map_err(io::Error::other)?;
        }
        let reply = self.scheduler.response_slot()?;
        let mut started = false;
        let result = self.client.start(
            &spec,
            Some(&mut |syscall| {
                let n = first(syscall)?;
                started |= n > 0;
                Ok(n)
            }),
        );
        let (pending, write_outcome) = match result {
            Ok(pending) => (Some(pending), Ok(())),
            Err(err) if started => (None, Err(err)),
            Err(err) => return Err(err),
        };
        Client::schedule(&self.scheduler, permit, Tracker::new(order), pending, Some(reply), None, None);
        write_outcome
    }
    fn capability(&self) -> String {
        self.capability.clone()
    }
    fn endpoint(&self) -> String {
        self.client.http.target.label()
    }
}

impl Drop for BinanceTransport {
    fn drop(&mut self) {
        self.client.stopping.store(true, Ordering::Release);
    }
}
