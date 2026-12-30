//! Unified market data adapter layer (supplement MC/1, MC-01 / MC-W2).
//!
//! This module is the market-fact boundary of the Reader:
//!
//! * controlled Binance Spot and USD-M Perp protocol adapters decode the real wire JSON
//!   shapes (depth snapshot/delta, aggTrade/trade, bookTicker, markPriceUpdate) into the
//!   frozen typed [`NormalizedMarketEvent`] contract;
//! * the same decoder feeds fixture files and a controlled loopback TCP feed (reconnect +
//!   source generation), and the historical adapter shares this exact typed boundary;
//! * a real paged copy-on-write book ([`CowBook`], backed by the `myrmeon-market-state`
//!   crate) is the single owner of the market ladder; the Reader applies snapshot/delta
//!   edits and publishes an exact compact cut from a pinned immutable version;
//! * [`RawArchive`] is an independent background writer with bounded outstanding work.
//!   The Reader never waits for disk. Capacity breaches and sink failures preserve the
//!   exact rejected or unwritten ranges. `written` counts confirmed writes and completeness
//!   requires a file readback of the whole session;
//! * sequencing/gap/reconnect are explicit: a bridge gap is *marked* (`Continuity::Gap`),
//!   never papered over with a fabricated valid cut.
//!
//! Declared [`AdapterCapability`] lists only what the actual feed provides. Perp
//! mark/index/funding/open-interest channels come only from a perp feed that carries
//! them; the Spot feed never invents them.

use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::Level;
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Digest, InstrumentId, Product, Side, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    AdapterCapability, ChannelKind, Continuity, HistoricalMarketAdapter, MarketDataAdapter,
    MarketPayload, NormalizedMarketEvent, QualityStatus, SourceBinding,
};
use myrmeon_core::sha256::{hex, sha256};
use myrmeon_core::time::{LogicalTime, TimelineId};
use myrmeon_market_state::safe::{BookLevel, BookRow, MarketState, MarketVersion};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub use myrmeon_core::wire_capabilities::{
    capability, source_bindings, WireAliases, WireProtocol, BINANCE_SPOT_SCHEMA, BINANCE_USDM_SCHEMA,
    RULES_VERSION,
};

fn parse_price(text: &str) -> Result<Price> {
    Price::parse(text)
}

fn parse_qty(text: &str) -> Result<Qty> {
    Qty::parse(text)
}

pub(crate) fn levels_from_wire(value: Option<&Json>) -> Result<Vec<Level>> {
    let Some(Json::Array(rows)) = value else {
        return Ok(Vec::new());
    };
    let mut levels = Vec::with_capacity(rows.len());
    for row in rows {
        let Json::Array(pair) = row else {
            return Err(EconError::InvalidJson("wire level is not a pair".into()));
        };
        if pair.len() < 2 {
            return Err(EconError::InvalidJson("wire level pair is too short".into()));
        }
        let price = pair[0]
            .as_str()
            .ok_or_else(|| EconError::InvalidJson("wire price is not a string".into()))?;
        let qty = pair[1]
            .as_str()
            .ok_or_else(|| EconError::InvalidJson("wire quantity is not a string".into()))?;
        levels.push(Level {
            price: parse_price(price)?,
            qty: parse_qty(qty)?,
        });
    }
    Ok(levels)
}

fn wire_ns(value: Option<&Json>) -> Result<Option<i64>> {
    value.map(|value| {
        value.as_i64().ok_or_else(|| EconError::InvalidJson("market timestamp must be integer milliseconds".into()))?
            .checked_mul(1_000_000).ok_or(EconError::Overflow("market timestamp"))
    }).transpose()
}

/// One decoded wire message (protocol semantics preserved before it becomes an event).
#[derive(Debug, Clone)]
pub enum WireMessage {
    Snapshot {
        update_id: u64,
        bids: Vec<Level>,
        asks: Vec<Level>,
        occurred_ns: Option<i64>,
    },
    Delta {
        first_update_id: u64,
        last_update_id: u64,
        prev_update_id: Option<u64>,
        bids: Vec<Level>,
        asks: Vec<Level>,
        occurred_ns: Option<i64>,
    },
    Trade {
        native_id: String,
        payload: MarketPayload,
        occurred_ns: Option<i64>,
    },
    MarkPrice {
        mark: Price,
        index: Option<Price>,
        funding: Option<Cash>,
        next_funding_ns: Option<i64>,
        occurred_ns: Option<i64>,
    },
    Quote {
        update_id: u64,
        bid: Option<Price>,
        bid_qty: Option<Qty>,
        ask: Option<Price>,
        ask_qty: Option<Qty>,
        occurred_ns: Option<i64>,
    },
}

/// Decode one Binance wire JSON document. Unknown channels are rejected explicitly; no
/// padded "everything zero" structure is produced.
pub fn decode_wire(protocol: WireProtocol, value: &Json, _legacy_fallback_ns: i64) -> Result<Vec<WireMessage>> {
    // Stream envelope: {"stream": "...", "data": {...}} -> inner document.
    let document = match value.get("data") {
        Some(inner) => inner,
        None => value,
    };
    if document
        .get("lastUpdateId")
        .and_then(Json::as_i64)
        .is_some()
        || document.bool_field("snapshot").unwrap_or(false)
    {
        let update_id = document.int_field("lastUpdateId")? as u64;
        return Ok(vec![WireMessage::Snapshot {
            update_id,
            bids: levels_from_wire(document.get("bids"))?,
            asks: levels_from_wire(document.get("asks"))?,
            occurred_ns: wire_ns(document.get("E").or_else(|| document.get("T")))?,
        }]);
    }
    if let Ok(kind) = document.str_field("e") {
        match kind {
            "depthUpdate" => {
                let first = document
                    .int_field("U")
                    .or_else(|_| document.int_field("u"))? as u64;
                let last = document.int_field("u")? as u64;
                let prev = document.get("pu").and_then(Json::as_i64).map(|v| v as u64);
                if protocol == WireProtocol::BinanceSpot && prev.is_some() {
                    return Err(EconError::Unsupported(
                        "spot depth update cannot carry a previous-update id",
                    ));
                }
                return Ok(vec![WireMessage::Delta {
                    first_update_id: first,
                    last_update_id: last,
                    prev_update_id: prev,
                    bids: levels_from_wire(document.get("b"))?,
                    asks: levels_from_wire(document.get("a"))?,
                    occurred_ns: wire_ns(document.get("E"))?,
                }]);
            }
            "aggTrade" | "trade" => {
                let aggregate = kind == "aggTrade";
                let id_field = if aggregate { "a" } else { "t" };
                let native = document
                    .int_field(id_field)
                    .map(|id| id.to_string())
                    .or_else(|_| document.str_field(id_field).map(str::to_string))?;
                let side = document.bool_field("m").ok().map(|maker_is_buyer| {
                    if maker_is_buyer {
                        Side::Sell
                    } else {
                        Side::Buy
                    }
                });
                let price = parse_price(document.str_field("p")?)?;
                let qty = parse_qty(document.str_field("q")?)?;
                let payload = if aggregate {
                    MarketPayload::AggregateTrade {
                        price, qty, side,
                        first_trade_id: document.get("f").map(|_| document.int_field("f")).transpose()?,
                        last_trade_id: document.get("l").map(|_| document.int_field("l")).transpose()?,
                    }
                } else {
                    MarketPayload::IndividualTrade { price, qty, side }
                };
                return Ok(vec![WireMessage::Trade {
                    native_id: native, payload,
                    occurred_ns: wire_ns(document.get("T"))?,
                }]);
            }
            "markPriceUpdate" => {
                if protocol != WireProtocol::BinanceUsdMPerp {
                    return Err(EconError::Unsupported(
                        "spot feed cannot provide perp mark/index/funding channels",
                    ));
                }
                let mark = parse_price(document.str_field("p")?)?;
                let index = document
                    .get("i")
                    .and_then(Json::as_str)
                    .map(parse_price)
                    .transpose()?;
                let funding = document
                    .get("r")
                    .and_then(Json::as_str)
                    .map(Cash::parse)
                    .transpose()?;
                return Ok(vec![WireMessage::MarkPrice {
                    mark,
                    index,
                    funding,
                    next_funding_ns: document.get("T").and_then(Json::as_i64)
                        .map(|ms|ms.checked_mul(1_000_000).ok_or(EconError::Overflow("funding milliseconds to nanoseconds"))).transpose()?,
                    occurred_ns: wire_ns(document.get("E"))?,
                }]);
            }
            "bookTicker" => {
                let update_id = document
                    .get("u")
                    .and_then(Json::as_i64)
                    .unwrap_or(0) as u64;
                let bid = document
                    .get("b")
                    .and_then(Json::as_str)
                    .map(parse_price)
                    .transpose()?;
                let ask = document
                    .get("a")
                    .and_then(Json::as_str)
                    .map(parse_price)
                    .transpose()?;
                let bid_qty = document
                    .get("B")
                    .and_then(Json::as_str)
                    .map(parse_qty)
                    .transpose()?;
                let ask_qty = document
                    .get("A")
                    .and_then(Json::as_str)
                    .map(parse_qty)
                    .transpose()?;
                return Ok(vec![WireMessage::Quote {
                    update_id,
                    bid,
                    bid_qty,
                    ask,
                    ask_qty,
                    occurred_ns: wire_ns(document.get("E").or_else(|| document.get("T")))?,
                }]);
            }
            other => {
                return Err(EconError::Unsupported(match other {
                    "kline" => "kline channel is not declared by this controlled feed",
                    _ => "unknown wire channel",
                }))
            }
        }
    }
    if document.get("b").is_some() && document.get("a").is_some() {
        let update_id = document
            .get("u")
            .and_then(Json::as_i64)
            .unwrap_or(0) as u64;
        return Ok(vec![WireMessage::Quote {
            update_id,
            bid: document
                .get("b")
                .and_then(Json::as_str)
                .map(parse_price)
                .transpose()?,
            bid_qty: document
                .get("B")
                .and_then(Json::as_str)
                .map(parse_qty)
                .transpose()?,
            ask: document
                .get("a")
                .and_then(Json::as_str)
                .map(parse_price)
                .transpose()?,
            ask_qty: document
                .get("A")
                .and_then(Json::as_str)
                .map(parse_qty)
                .transpose()?,
            occurred_ns: wire_ns(document.get("E").or_else(|| document.get("T")))?,
        }]);
    }
    Err(EconError::Unsupported(
        "unknown wire document: no declared channel matched",
    ))
}

// ---------------------------------------------------------------------------------------
// I07: real Binance public Spot / USD-M Perp feeds over mature WS/HTTP/TLS crates
// ---------------------------------------------------------------------------------------
//
// Implemented directly from the official Binance docs snapshot recorded in
// evidence/r1-market/docs/ (retrieved 2026-12-02; see BINANCE_DOCS_REVISION):
//
//  * Spot WebSocket Market Streams (`/stream?streams=` combined stream envelope
//    `{"stream","data"}`): diff depth `@depth@100ms` with `U`/`u`, `aggTrade`,
//    `bookTicker`; REST `GET /api/v3/depth` snapshot (`lastUpdateId`), and
//    `GET /api/v3/exchangeInfo?symbol=` for the symbol filters (tick/step/min-notional).
//  * USD-M Futures WebSocket Market Streams (same combined envelope): diff depth with
//    `U`/`u`/`pu`, `aggTrade`, `bookTicker`, `markPrice@1s`; REST `GET /fapi/v1/depth`
//    snapshot and `GET /fapi/v1/exchangeInfo` for the symbol filters.
//
// Sequencing is the documented snapshot-bridge: a WS connection is opened first, then a
// REST snapshot is fetched and injected as the first frame (so deltas received during the
// fetch are buffered by the stream, never lost), and the existing BridgeState applies the
// documented rule (drop `u <= lastUpdateId`, require `U <= lastUpdateId+1` / `pu`
// continuity, mark a gap explicitly, never fabricate). A fresh snapshot is fetched on
// every (re)connect. Only read-only public endpoints are used: no private key, no order,
// no account and no user-data endpoint is referenced by this module.

/// Official docs revision this real adapter was implemented and verified against.
pub const BINANCE_DOCS_REVISION: &str =
    "binance-spot-api-docs + binance-usds-margined-futures-api-docs @ 2026-12-02";
/// Spot combined WebSocket market stream base (official public endpoint).
pub const BINANCE_SPOT_WS_BASE: &str =
    "wss://stream.binance.com:9443/stream?streams=";
/// USD-M Futures combined WebSocket market stream base (official public endpoint).
pub const BINANCE_USDM_WS_BASE: &str = "wss://fstream.binance.com/public/stream?streams=";
/// Spot public REST base.
pub const BINANCE_SPOT_REST_BASE: &str = "https://api.binance.com";
/// USD-M Futures public REST base.
pub const BINANCE_USDM_REST_BASE: &str = "https://fapi.binance.com";
/// Binance Spot official REST depth limits (documented valid values, max 5000). 5000 is the
/// engineering target for full-depth initial book rebuilding; it is not an absolute-limit claim.
pub const BINANCE_SPOT_SNAPSHOT_DEPTH: u32 = 5000;
/// Binance USD-M official REST depth limits (documented valid values, max 1000).
pub const BINANCE_USDM_SNAPSHOT_DEPTH: u32 = 1000;
/// Documented valid Spot REST depth limits.
pub const BINANCE_SPOT_DEPTH_LIMITS: &[u32] = &[5, 10, 20, 50, 100, 500, 1000, 5000];
/// Documented valid USD-M REST depth limits.
pub const BINANCE_USDM_DEPTH_LIMITS: &[u32] = &[5, 10, 20, 50, 100, 500, 1000];

/// Protocol default `snapshot_depth` used when the Reader config does not declare it.
pub fn default_snapshot_depth(protocol: WireProtocol) -> u32 {
    match protocol {
        WireProtocol::BinanceSpot => BINANCE_SPOT_SNAPSHOT_DEPTH,
        WireProtocol::BinanceUsdMPerp => BINANCE_USDM_SNAPSHOT_DEPTH,
    }
}

/// Strictly validate the configured initial book snapshot depth against the documented valid
/// REST limits for the protocol. Unsupported values are rejected, never silently clamped.
pub fn validate_snapshot_depth(protocol: WireProtocol, depth: u32) -> Result<u32> {
    let (valid, max) = match protocol {
        WireProtocol::BinanceSpot => (BINANCE_SPOT_DEPTH_LIMITS, BINANCE_SPOT_SNAPSHOT_DEPTH),
        WireProtocol::BinanceUsdMPerp => (BINANCE_USDM_DEPTH_LIMITS, BINANCE_USDM_SNAPSHOT_DEPTH),
    };
    if depth == 0 || depth > max || !valid.contains(&depth) {
        return Err(EconError::InvalidInput(format!(
            "snapshot_depth {depth} is not a documented Binance {} REST depth limit (valid: {:?}, max {max})",
            protocol.as_str(),
            valid
        )));
    }
    Ok(depth)
}

/// One official public endpoint set for a protocol/instrument. `ws_url`/`rest_base` can be
/// overridden (controlled loopback fixtures/tests use `ws://127.0.0.1`/`http://127.0.0.1`).
#[derive(Debug, Clone)]
pub struct BinancePublicEndpoints {
    pub protocol: WireProtocol,
    pub instrument: String,
    pub ws_url: String,
    pub market_ws_url: Option<String>,
    pub rest_base: String,
    pub streams: Vec<String>,
    pub docs_revision: &'static str,
}

impl BinancePublicEndpoints {
    /// Official Spot public feed for one instrument.
    pub fn spot(instrument: &str) -> Result<BinancePublicEndpoints> {
        BinancePublicEndpoints::from_config(
            WireProtocol::BinanceSpot,
            instrument,
            None,
            None,
            None,
        )
    }

    /// Official USD-M Perp public feed for one instrument.
    pub fn usdm_perp(instrument: &str) -> Result<BinancePublicEndpoints> {
        BinancePublicEndpoints::from_config(
            WireProtocol::BinanceUsdMPerp,
            instrument,
            None,
            None,
            None,
        )
    }

    /// Build the endpoint set, optionally overriding the WS URL and REST base (controlled
    /// fixtures/tests) and appending extra documented stream names. Extra `wire_subscribe`
    /// names are appended to defaults when constructing a URL. An explicit combined/raw
    /// stream URL supplies the actual stream declaration and takes precedence over extras;
    /// IndividualTrade is advertised only when that configured Spot stream is present.
    pub fn from_config(
        protocol: WireProtocol,
        instrument: &str,
        ws_override: Option<&str>,
        rest_override: Option<&str>,
        extra_streams: Option<&str>,
    ) -> Result<BinancePublicEndpoints> {
        let symbol = instrument.to_ascii_lowercase();
        if symbol.is_empty()
            || !symbol
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
        {
            return Err(EconError::InvalidInput(format!(
                "public feed instrument {instrument} is not a valid symbol"
            )));
        }
        let mut streams = match protocol {
            WireProtocol::BinanceSpot => vec![
                format!("{symbol}@depth@100ms"),
                format!("{symbol}@aggTrade"),
                format!("{symbol}@bookTicker"),
            ],
            WireProtocol::BinanceUsdMPerp => vec![
                format!("{symbol}@depth@100ms"),
                format!("{symbol}@aggTrade"),
                format!("{symbol}@bookTicker"),
                format!("{symbol}@markPrice@1s"),
            ],
        };
        if let Some(extra) = extra_streams {
            for name in extra.split(',') {
                let name = name.trim();
                if name.ends_with("@trade") && (protocol != WireProtocol::BinanceSpot || name != format!("{symbol}@trade")) {
                    return Err(EconError::InvalidInput("individual trade stream requires the configured Binance Spot symbol".into()));
                }
                if !name.is_empty() && !streams.iter().any(|existing| existing == name) {
                    streams.push(name.to_string());
                }
            }
        }
        // An explicit Binance URL already specifies its actual subscriptions. Do not
        // advertise defaults/extra_streams while silently connecting to a different set:
        // notably, @trade must retain the INDIVIDUAL_TRADE capability and binding.
        if let Some(url) = ws_override {
            if let Some(actual) = Self::override_streams(url)? {
                for name in &actual {
                    if name.ends_with("@trade")
                        && (protocol != WireProtocol::BinanceSpot || name != &format!("{symbol}@trade"))
                    {
                        return Err(EconError::InvalidInput(
                            "individual trade stream requires the configured Binance Spot symbol".into(),
                        ));
                    }
                }
                streams = actual;
            }
        }
        let (ws_url, market_ws_url) = match (ws_override, protocol) {
            (Some(url),_) => (url.to_owned(),None),
            (None,WireProtocol::BinanceSpot) => (format!("{BINANCE_SPOT_WS_BASE}{}", streams.join("/")),None),
            (None,WireProtocol::BinanceUsdMPerp) => {
                let (public,market):(Vec<_>,Vec<_>)=streams.iter().partition(|name|name.contains("@depth") || name.ends_with("@bookTicker"));
                (format!("{BINANCE_USDM_WS_BASE}{}", public.into_iter().cloned().collect::<Vec<_>>().join("/")),
                Some(format!("wss://fstream.binance.com/market/stream?streams={}",market.into_iter().cloned().collect::<Vec<_>>().join("/"))))
            }
        };
        let rest_base = match rest_override {
            Some(base) => base.trim_end_matches('/').to_string(),
            None => match protocol {
                WireProtocol::BinanceSpot => BINANCE_SPOT_REST_BASE.to_string(),
                WireProtocol::BinanceUsdMPerp => BINANCE_USDM_REST_BASE.to_string(),
            },
        };
        Ok(BinancePublicEndpoints {
            protocol,
            instrument: instrument.to_string(),
            ws_url,
            market_ws_url,
            rest_base,
            streams,
            docs_revision: BINANCE_DOCS_REVISION,
        })
    }

    /// Return explicit combined/raw-stream subscriptions. A bare controlled fixture URL
    /// retains its configured declaration; it does not falsely imply an official stream.
    fn override_streams(url: &str) -> Result<Option<Vec<String>>> {
        let uri = url.parse::<tungstenite::http::Uri>()
            .map_err(|error| EconError::InvalidInput(format!("invalid public WS URL: {error}")))?;
        let mut selected = None;
        for part in uri.query().unwrap_or("").split('&') {
            if let Some(("streams", names)) = part.split_once('=') {
                if selected.is_some() {
                    return Err(EconError::InvalidInput("duplicate WS streams parameter".into()));
                }
                let decoded = percent_encoding::percent_decode_str(names).decode_utf8()
                    .map_err(|_| EconError::InvalidInput("invalid WS stream encoding".into()))?;
                selected = Some(decoded.split('/').map(str::to_string).collect::<Vec<_>>());
            }
        }
        if selected.is_none() {
            if let Some(name) = uri.path().strip_prefix("/ws/") {
                let decoded = percent_encoding::percent_decode_str(name).decode_utf8()
                    .map_err(|_| EconError::InvalidInput("invalid WS stream encoding".into()))?;
                selected = Some(vec![decoded.into_owned()]);
            }
        }
        if selected.as_ref().is_some_and(|names| names.iter().any(|name| name.is_empty() || name.contains(char::is_whitespace))) {
            return Err(EconError::InvalidInput("empty or malformed WS stream name".into()));
        }
        Ok(selected)
    }

    /// Documented public depth snapshot URL for this protocol/instrument.
    pub fn depth_url(&self, limit: u32) -> String {
        let symbol = self.instrument.to_ascii_uppercase();
        match self.protocol {
            WireProtocol::BinanceSpot => format!(
                "{}/api/v3/depth?symbol={symbol}&limit={limit}",
                self.rest_base
            ),
            WireProtocol::BinanceUsdMPerp => format!(
                "{}/fapi/v1/depth?symbol={symbol}&limit={limit}",
                self.rest_base
            ),
        }
    }

    /// Documented public exchange-info URL for the symbol filters.
    pub fn exchange_info_url(&self) -> String {
        let symbol = self.instrument.to_ascii_uppercase();
        match self.protocol {
            WireProtocol::BinanceSpot => format!(
                "{}/api/v3/exchangeInfo?symbol={symbol}",
                self.rest_base
            ),
            // The USD-M exchangeInfo endpoint documents no symbol filter; the full snapshot is
            // fetched and the declared symbol is selected (still read-only/public).
            WireProtocol::BinanceUsdMPerp => format!("{}/fapi/v1/exchangeInfo", self.rest_base),
        }
    }

    /// True when this endpoint set points at a local controlled fixture (tests only).
    pub fn is_local(&self) -> bool {
        self.ws_url.contains("127.0.0.1") || self.ws_url.contains("localhost")
    }

    /// Honest transport identity: a local WS/HTTP pair is a controlled fixture, never a
    /// claim of live public qualification.
    pub fn transport(&self) -> &'static str {
        if self.is_local() {
            "controlled-ws-http-fixture"
        } else {
            "public-ws-tls-direct"
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("protocol", Json::str(self.protocol.as_str()))
            .set("instrument", Json::str(self.instrument.clone()))
            .set("ws_url", Json::str(self.ws_url.clone()))
            .set("market_ws_url", self.market_ws_url.as_ref().map(Json::str).unwrap_or(Json::Null))
            .set("rest_base", Json::str(self.rest_base.clone()))
            .set(
                "streams",
                Json::array(
                    self.streams
                        .iter()
                        .map(|stream| Json::str(stream.clone()))
                        .collect(),
                ),
            )
            .set("docs_revision", Json::str(self.docs_revision))
            .set("transport", Json::str(self.transport()))
            .set("read_only_public", Json::Bool(true))
            .set("private_channels", Json::Bool(false))
    }
}

/// Actual Binance symbol filters from the public `exchangeInfo` response (declared, never
/// invented). Used to validate the REST depth snapshot against the real tick size / lot step
/// before it can become market input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolRules {
    pub symbol: String,
    pub status: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub price_tick: Option<String>,
    pub qty_step: Option<String>,
    pub min_qty: Option<String>,
    pub max_qty: Option<String>,
    pub min_notional: Option<String>,
}

impl SymbolRules {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("symbol", Json::str(self.symbol.clone()))
            .set("status", Json::str(self.status.clone()))
            .set("base_asset", Json::str(self.base_asset.clone()))
            .set("quote_asset", Json::str(self.quote_asset.clone()))
            .set(
                "price_tick",
                match &self.price_tick {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "qty_step",
                match &self.qty_step {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "min_qty",
                match &self.min_qty {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "max_qty",
                match &self.max_qty {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "min_notional",
                match &self.min_notional {
                    Some(value) => Json::str(value.clone()),
                    None => Json::Null,
                },
            )
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    /// The same limit-order filters apply to a recorded venue and to an approved
    /// Binance order. Zero-valued exchange filters are disabled.
    pub fn order_violation(&self, price: Price, qty: Qty) -> Result<Option<&'static str>> {
        let read = |field: &Option<String>| field.as_deref().map(Cash::parse).transpose();
        let price_raw = i128::from(price.raw());
        let qty_raw = i128::from(qty.raw());
        Ok(if read(&self.price_tick)?.is_some_and(|v| v.is_positive() && price_raw % v.raw() != 0) {
            Some("PRICE_TICK")
        } else if read(&self.qty_step)?.is_some_and(|v| v.is_positive() && qty_raw % v.raw() != 0) {
            Some("QUANTITY_STEP")
        } else if read(&self.min_qty)?.is_some_and(|v| qty_raw < v.raw()) {
            Some("MINIMUM_QUANTITY")
        } else if read(&self.max_qty)?.is_some_and(|v| v.is_positive() && qty_raw > v.raw()) {
            Some("MAXIMUM_QUANTITY")
        } else if let Some(minimum) = read(&self.min_notional)? {
            (price.mul_qty_floor(qty)? < minimum).then_some("MINIMUM_NOTIONAL")
        } else {
            None
        })
    }

    /// Validate wire levels against the real exchange filters. A level that violates the
    /// declared tick/step is rejected explicitly instead of silently rounded/fabricated.
    pub fn validate_levels(&self, bids: &[Level], asks: &[Level]) -> Result<()> {
        use crate::instrument_precision::{check, quantity};
        let tick = self.price_tick.as_deref().map(|s| check("tickSize", s).map(Price::from_raw)).transpose()?;
        let qty = |name, value: &Option<String>| value.as_deref().map(|s| quantity(name, s).map(Qty::from_raw)).transpose();
        let step = qty("stepSize", &self.qty_step)?;
        let min_qty = qty("minQty", &self.min_qty)?;
        let max_qty = qty("maxQty", &self.max_qty)?;
        for level in bids.iter().chain(asks.iter()) {
            if let Some(tick) = tick {
                if tick.raw() > 0 && level.price.raw() % tick.raw() != 0 {
                    return Err(EconError::InvalidInput(format!(
                        "public snapshot price {} violates exchange tick size {}",
                        level.price.to_canonical(),
                        tick.to_canonical()
                    )));
                }
            }
            if let Some(step) = step {
                if step.raw() > 0 && level.qty.raw() % step.raw() != 0 {
                    return Err(EconError::InvalidInput(format!(
                        "public snapshot quantity {} violates exchange lot step {}",
                        level.qty.to_canonical(),
                        step.to_canonical()
                    )));
                }
            }
            if let Some(min) = min_qty {
                if level.qty < min {
                    return Err(EconError::InvalidInput(format!(
                        "public snapshot quantity {} is below the exchange minimum {}",
                        level.qty.to_canonical(),
                        min.to_canonical()
                    )));
                }
            }
            if let Some(max) = max_qty {
                if max.raw() > 0 && level.qty > max {
                    return Err(EconError::InvalidInput(format!(
                        "public snapshot quantity {} exceeds the exchange maximum {}",
                        level.qty.to_canonical(),
                        max.to_canonical()
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Parse the real public `exchangeInfo` response for the declared symbol. Never invents a
/// missing filter: absent filters stay `None` and are reported as such.
pub fn parse_symbol_rules(
    protocol: WireProtocol,
    value: &Json,
    symbol: &str,
) -> Result<SymbolRules> {
    let wanted = symbol.to_ascii_uppercase();
    let symbols = value
        .get("symbols")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("exchangeInfo carries no symbols array".into()))?;
    let symbol_value = symbols
        .iter()
        .find(|item| {
            item.str_field("symbol")
                .map(|declared| declared.eq_ignore_ascii_case(&wanted))
                .unwrap_or(false)
        })
        .ok_or_else(|| {
            EconError::Unsupported(match protocol {
                WireProtocol::BinanceSpot => "symbol is not listed on Binance Spot",
                WireProtocol::BinanceUsdMPerp => "symbol is not listed on Binance USD-M Futures",
            })
        })?;
    let mut rules = SymbolRules {
        symbol: symbol_value
            .str_field("symbol")
            .unwrap_or(&wanted)
            .to_string(),
        status: symbol_value.str_field("status").unwrap_or("").to_string(),
        base_asset: symbol_value.str_field("baseAsset").unwrap_or("").to_string(),
        quote_asset: symbol_value
            .str_field("quoteAsset")
            .unwrap_or("")
            .to_string(),
        ..SymbolRules::default()
    };
    if let Some(filters) = symbol_value.get("filters").and_then(Json::as_array) {
        for filter in filters {
            let kind = filter.str_field("filterType").unwrap_or("");
            match kind {
                "PRICE_FILTER" => {
                    if let Ok(tick) = filter.str_field("tickSize") {
                        rules.price_tick = Some(tick.to_string());
                    }
                }
                "LOT_SIZE" => {
                    if let Ok(step) = filter.str_field("stepSize") {
                        rules.qty_step = Some(step.to_string());
                    }
                    if let Ok(min) = filter.str_field("minQty") {
                        rules.min_qty = Some(min.to_string());
                    }
                    if let Ok(max) = filter.str_field("maxQty") {
                        rules.max_qty = Some(max.to_string());
                    }
                }
                "NOTIONAL" | "MIN_NOTIONAL" => {
                    if let Ok(min) = filter.str_field("minNotional") {
                        rules.min_notional = Some(min.to_string());
                    } else if let Ok(min) = filter.str_field("notional") {
                        rules.min_notional = Some(min.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(rules)
}

/// Honest public HTTP accounting for evidence and the Reader report.
#[derive(Debug, Clone, Default)]
pub struct PublicHttpReport {
    pub requests: u64,
    pub failures: u64,
    pub bytes_total: u64,
    pub last_status: Option<u16>,
    pub last_url: Option<String>,
    pub last_error: Option<String>,
}

impl PublicHttpReport {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("requests", Json::int(self.requests as i64))
            .set("failures", Json::int(self.failures as i64))
            .set("bytes_total", Json::int(self.bytes_total as i64))
            .set(
                "last_status",
                match self.last_status {
                    Some(status) => Json::int(status as i64),
                    None => Json::Null,
                },
            )
            .set(
                "last_url",
                match &self.last_url {
                    Some(url) => Json::str(url.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "last_error",
                match &self.last_error {
                    Some(error) => Json::str(error.clone()),
                    None => Json::Null,
                },
            )
    }
}

/// Blocking HTTPS JSON client on ureq/rustls (public endpoints only, bounded timeout and a
/// body-size guard for the documented public responses).
pub struct BinanceHttpClient {
    agent: ureq::Agent,
    exchange_agent: Option<ureq::Agent>,
    timeout_ms: u64,
    report: PublicHttpReport,
}

impl std::fmt::Debug for BinanceHttpClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BinanceHttpClient")
            .field("timeout_ms", &self.timeout_ms)
            .field("report", &self.report)
            .finish()
    }
}

impl BinanceHttpClient {
    pub fn new(timeout_ms: u64) -> BinanceHttpClient {
        let timeout_ms = timeout_ms.max(1);
        let config = ureq::config::Config::builder()
            .timeout_global(Some(Duration::from_millis(timeout_ms)))
            .http_status_as_error(true)
            // Public REST denies redirects explicitly. ureq 3.5.2 defaults to ten
            // followed redirects (cross-host Location, credential/proxy/TLS identity and
            // the request's absolute deadline would all change silently), so one
            // request is one connection to the configured allowlisted endpoint; a 3xx
            // stays a visible error and is never followed.
            .max_redirects(0)
            .build();
        BinanceHttpClient {
            agent: ureq::Agent::new_with_config(config),
            exchange_agent: None,
            timeout_ms,
            report: PublicHttpReport::default(),
        }
    }

    pub fn report(&self) -> &PublicHttpReport {
        &self.report
    }

    fn note_error(&mut self, url: &str, error: String) {
        self.report.failures += 1;
        self.report.last_error = Some(error);
        self.report.last_url = Some(url.to_string());
    }

    /// GET one public JSON document. Any transport/status/shape failure is returned as a real
    /// error; no empty/default document is fabricated.
    pub fn get_json(&mut self, url: &str) -> Result<Json> {
        Json::parse(&self.get_text(url)?)
    }

    fn get_text(&mut self, url: &str) -> Result<String> {
        self.report.requests += 1;
        let agent = if url.starts_with("https://") && std::env::var_os("MYRMEON_EXCHANGE_PROXY").is_some() {
            if self.exchange_agent.is_none() {
                let proxy = crate::exchange_network::http_proxy().map_err(|e| EconError::InvalidInput(e.to_string()))?;
                self.exchange_agent = Some(ureq::Agent::new_with_config(ureq::config::Config::builder()
                    .proxy(proxy).timeout_global(Some(Duration::from_millis(self.timeout_ms)))
                    .max_redirects(0).build()));
            }
            self.exchange_agent.as_ref().expect("exchange HTTP client initialized")
        } else { &self.agent };
        let mut response = match agent
            .get(url)
            .header("User-Agent", "myrmeon-c-reader/2.1 (read-only public market data)")
            .call()
        {
            Ok(response) => response,
            Err(error) => {
                self.note_error(url, format!("public HTTP GET {url}: {error}"));
                return Err(EconError::InvalidInput(format!(
                    "public HTTP GET {url}: {error}"
                )));
            }
        };
        self.report.last_status = Some(response.status().as_u16());
        self.report.last_url = Some(url.to_string());
        let text = match response.body_mut().read_to_string() {
            Ok(text) => text,
            Err(error) => {
                self.note_error(url, format!("public HTTP body {url}: {error}"));
                return Err(EconError::InvalidInput(format!(
                    "public HTTP body {url}: {error}"
                )));
            }
        };
        self.report.bytes_total = self.report.bytes_total.saturating_add(text.len() as u64);
        Ok(text)
    }
}

/// One blocking WebSocket session over tungstenite + rustls TLS. Only text/binary market
/// frames are returned; control frames are handled here (Ping answered with Pong).
pub struct BinanceWsSession {
    socket: crate::exchange_network::PublicWebSocket,
    messages: u64,
    route: &'static str,
}

impl std::fmt::Debug for BinanceWsSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BinanceWsSession")
            .field("messages", &self.messages)
            .finish()
    }
}

impl BinanceWsSession {
    pub fn connect(url: &str, read_timeout_ms: u64) -> Result<BinanceWsSession> {
        let (mut socket, proxied) = crate::exchange_network::websocket_routed(url, Duration::from_millis(read_timeout_ms.max(1))).map_err(|error| {
            EconError::InvalidInput(format!("public WS connect {url}: {error}"))
        })?;
        let timeout = Some(Duration::from_millis(read_timeout_ms.max(1)));
        let route = match socket.get_ref() {
            tungstenite::stream::MaybeTlsStream::Plain(_) => "public-ws-direct",
            _ if proxied => "public-ws-tls-proxy",
            _ => "public-ws-tls-direct",
        };
        match socket.get_mut() {
            tungstenite::stream::MaybeTlsStream::Plain(stream) => {
                let _ = stream.set_read_timeout(timeout);
                let _ = stream.set_write_timeout(timeout);
                let _ = stream.set_nodelay(true);
            }
            tungstenite::stream::MaybeTlsStream::Rustls(stream) => {
                let _ = stream.sock.set_read_timeout(timeout);
                let _ = stream.sock.set_write_timeout(timeout);
                let _ = stream.sock.set_nodelay(true);
            }
            _ => {}
        }
        Ok(BinanceWsSession {
            socket,
            messages: 0,
            route,
        })
    }

    /// Next data frame. `Ok(None)` is a clean server close; any transport error is an error
    /// (the caller decides whether to reconnect within its declared budget).
    pub fn next_text(&mut self) -> Result<Option<String>> {
        loop {
            match self.socket.read() {
                Ok(tungstenite::Message::Text(text)) => {
                    self.messages += 1;
                    let _ = self.socket.flush();
                    return Ok(Some(text.as_str().to_string()));
                }
                Ok(tungstenite::Message::Binary(bytes)) => {
                    self.messages += 1;
                    let _ = self.socket.flush();
                    return Ok(Some(String::from_utf8_lossy(&bytes).to_string()));
                }
                Ok(tungstenite::Message::Ping(payload)) => {
                    self.socket
                        .send(tungstenite::Message::Pong(payload))
                        .and_then(|_| self.socket.flush())
                        .map_err(|error| {
                            EconError::InvalidInput(format!("public WS pong: {error}"))
                        })?;
                    continue;
                }
                Ok(tungstenite::Message::Pong(_)) => continue,
                Ok(tungstenite::Message::Close(_)) => return Ok(None),
                Ok(tungstenite::Message::Frame(_)) => continue,
                Err(error) => {
                    return Err(EconError::InvalidInput(format!(
                        "public WS read: {error}"
                    )))
                }
            }
        }
    }

    pub fn messages(&self) -> u64 {
        self.messages
    }
}

fn wall_ns() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after Unix epoch").as_nanos().min(i64::MAX as u128) as i64
}

/// WS streams on different Binance routes have independent blocking readers. The
/// timestamp is captured by the reader that received the frame, before queueing.
#[derive(Debug)]
pub struct MarketSockets {
    frames: Receiver<Result<Option<(String,i64)>>>,
    interrupts: Vec<TcpStream>,
    closing:bool,
    close_error:Option<EconError>,
    readers: Vec<thread::JoinHandle<()>>,
    routes: Vec<&'static str>,
}
impl MarketSockets {
    fn next_received(&mut self)->Result<Option<(String,i64)>> {
        loop {
            match self.frames.recv() {
                Ok(Ok(Some(item))) => return Ok(Some(item)),
                Ok(end) => {
                    if !self.closing {
                        self.closing=true;
                        self.close_error=end.err();
                        for socket in &self.interrupts {let _=socket.shutdown(std::net::Shutdown::Both);}
                    }
                }
                Err(_) => return self.close_error.take().map_or(Ok(None),Err),
            }
        }
    }

    /// Idle-aware receive used by the Reader's non-blocking refresh scheduler. A timeout keeps
    /// the WebSocket session open and reports `Idle`; the Reader continues normal work.
    fn next_received_poll(&mut self, idle: Duration) -> Option<Result<Option<(String, i64)>>> {
        loop {
            match self.frames.recv_timeout(idle) {
                Ok(Ok(Some(item))) => return Some(Ok(Some(item))),
                Ok(end) => {
                    if !self.closing {
                        self.closing = true;
                        self.close_error = end.err();
                        for socket in &self.interrupts { let _ = socket.shutdown(std::net::Shutdown::Both); }
                    }
                    // Same drain contract as next_received: preserve the error
                    // until all producer handles have ended, rather than dropping it.
                }
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return Some(self.close_error.take().map_or(Ok(None), Err)),
            }
        }
    }
    fn connect(endpoints: &BinancePublicEndpoints, timeout: u64) -> Result<Self> {
        let (tx,frames)=channel();
        let mut sockets=Self{frames,interrupts:Vec::new(),readers:Vec::new(),closing:false,close_error:None,routes:Vec::new()};
        for url in std::iter::once(&endpoints.ws_url).chain(endpoints.market_ws_url.iter()) {
            let mut ws=BinanceWsSession::connect(url,timeout)?;
            sockets.routes.push(ws.route);
            let stream=match ws.socket.get_ref(){
                tungstenite::stream::MaybeTlsStream::Plain(s)=>s,
                tungstenite::stream::MaybeTlsStream::Rustls(s)=>&s.sock,
                _=>return Err(EconError::Unsupported("unsupported WS transport")),
            };
            sockets.interrupts.push(stream.try_clone().map_err(|e|EconError::InvalidInput(e.to_string()))?);
            let sender=tx.clone();
            sockets.readers.push(thread::spawn(move||loop {
                let item=ws.next_text().map(|text|text.map(|text|(text,wall_ns())));
                let ended=!matches!(item,Ok(Some(_)));
                if sender.send(item).is_err() || ended {break;}
            }));
        }
        Ok(sockets)
    }
}
impl Drop for MarketSockets {
    fn drop(&mut self) {
        for s in &self.interrupts {let _=s.shutdown(std::net::Shutdown::Both);}
        for thread in self.readers.drain(..) {let _=thread.join();}
    }
}

/// Where the controlled wire frames come from: a fixture file, a controlled loopback feed,
/// or a real public newline-JSON/TCP market feed. All three share the same decoder and typed
/// boundary; only the fixture source is claimed as a deterministic test.
#[derive(Debug)]
pub enum WireSource {
    Fixture {
        lines: Vec<String>,
        index: usize,
    },
    Loopback {
        addr: String,
        stream: Option<BufReader<TcpStream>>,
        last_error: Option<String>,
        reconnects: u32,
        max_reconnects: u32,
        connect_timeout_ms: u64,
        /// Optional subscribe document written once on every (re)connect. A real public
        /// JSONL/TCP market relay uses this to subscribe the declared channels; the
        /// controlled loopback fixture path leaves it `None`.
        subscribe: Option<String>,
        /// True: this is a real public-market endpoint path (not a test fixture).
        public: bool,
    },
    /// Real public Binance WebSocket market stream (Spot or USD-M Perp) with REST
    /// snapshot/rules on a blocked, independent thread. Only public/read-only endpoints.
    PublicWs {
        endpoints: Box<BinancePublicEndpoints>,
        client: BinanceHttpClient,
        session: Option<MarketSockets>,
        last_received: i64,
        pending: VecDeque<String>,
        reconnects: u32,
        max_reconnects: u32,
        read_timeout_ms: u64,
        snapshot_depth: u32,
        rules: Option<SymbolRules>,
        rest_snapshots: u64,
        /// Cumulative data frames decoded from the WS session(s) (never a capability claim).
        ws_messages: u64,
        last_snapshot_digest: Option<String>,
        /// Actual level counts of the most recent snapshot decoded from the live feed.
        last_snapshot_bids: u32,
        last_snapshot_asks: u32,
        last_error: Option<String>,
        backoff_ms: u64,
        /// Bounded exponential reconnect attempt counter (reset once a session is live).
        reconnect_attempt: u32,
        /// Earliest instant the next reconnect attempt may run (bounded backoff + jitter).
        retry_not_before: Option<Instant>,
    },
}

/// Public-WS reconnect backoff ceiling: exponential from the configured base is capped
/// here so a long outage keeps a slow, bounded retry cadence instead of either hot
/// looping or hammering the endpoint forever.
const WS_RECONNECT_MAX_MS: u64 = 30_000;
/// A single wait never blocks longer than one slice: the caller stays responsive to the
/// bounded deadlines/STOP path and the retry cadence is never a spin loop.
const WS_RECONNECT_SLEEP_SLICE: Duration = Duration::from_millis(100);

/// Bounded exponential delay with *reproducible* jitter for public-WS reconnects.
/// `attempt` starts at 1; the deterministic mix of the attempt number is stable across
/// runs (no wall-clock/entropy input), so tests and evidence can reproduce it exactly.
pub(crate) fn ws_reconnect_delay(attempt: u32, base_ms: u64) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    let exponential = base_ms.max(1).saturating_mul(1u64 << shift).min(WS_RECONNECT_MAX_MS);
    let jitter_span = (exponential / 4).max(1);
    let mut mixed = u64::from(attempt)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(0x2545_F491_4F6C_DD1D);
    mixed ^= mixed >> 33;
    mixed = mixed.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    mixed ^= mixed >> 33;
    let jitter = mixed % jitter_span;
    Duration::from_millis(exponential.saturating_add(jitter))
}

impl WireSource {
    /// Record one failed/cleanly-closed public-WS session and schedule the next bounded
    /// reconnect. Abort/gap/clean-close paths all pass through this single scheduler, so no
    /// path can reconnect in a spin loop or bypass the exponential+jitter backoff.
    fn schedule_ws_reconnect(&mut self) {
        let now = Instant::now();
        if let WireSource::PublicWs {
            reconnect_attempt,
            retry_not_before,
            backoff_ms,
            ..
        } = self
        {
            *reconnect_attempt = reconnect_attempt.saturating_add(1);
            let delay = ws_reconnect_delay(*reconnect_attempt, *backoff_ms);
            *retry_not_before = Some(now + delay);
        }
    }

    /// Wait (bounded) for the scheduled reconnect window. `true` = an attempt may run now.
    /// The wait is sliced so it is bounded/interrupt-responsive; this is not a spin loop.
    fn wait_ws_retry(&mut self, idle: Duration) -> bool {
        let WireSource::PublicWs {
            retry_not_before,
            ..
        } = self
        else {
            return true;
        };
        let Some(not_before) = *retry_not_before else {
            return true;
        };
        let now = Instant::now();
        match not_before.checked_duration_since(now) {
            None => {
                *retry_not_before = None;
                true
            }
            Some(remaining) => {
                let slice = remaining.min(idle.max(WS_RECONNECT_SLEEP_SLICE)).max(Duration::from_millis(1));
                std::thread::sleep(slice);
                if Instant::now() >= not_before {
                    *retry_not_before = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Clear reconnect backoff state only after a real session is established
    /// (success/generation-advance logic; a failed/clean-closed session keeps its state).
    fn clear_ws_retry(&mut self) {
        if let WireSource::PublicWs {
            reconnect_attempt,
            retry_not_before,
            ..
        } = self
        {
            *reconnect_attempt = 0;
            *retry_not_before = None;
        }
    }

    /// One public-WS session ended without a usable session: mark it absent and enter the
    /// shared bounded reconnect scheduler. Both the clean-close (`Ok(None)`) path and the
    /// transport-error path call this, so neither can reconnect immediately/hot-loop.
    fn on_ws_session_closed(&mut self, error: Option<String>) {
        if let WireSource::PublicWs {
            session,
            last_error,
            ..
        } = self
        {
            *session = None;
            if let Some(error) = error {
                *last_error = Some(error);
            }
        }
        self.schedule_ws_reconnect();
    }
}

impl WireSource {
    fn provides_individual_trades(&self, instrument: &str) -> bool {
        let stream = format!("{}@trade", instrument.to_ascii_lowercase());
        match self {
            WireSource::PublicWs { endpoints, .. } => endpoints.streams.contains(&stream),
            WireSource::Fixture { lines, .. } => lines.iter().any(|line| {
                Json::parse(line).is_ok_and(|doc| {
                    doc.get("data").unwrap_or(&doc).str_field("e") == Ok("trade")
                })
            }),
            WireSource::Loopback { subscribe, .. } => subscribe.as_deref().is_some_and(|text| {
                Json::parse(text).is_ok_and(|doc| doc.get("params").and_then(Json::as_array)
                    .is_some_and(|params| params.iter().any(|name| name.as_str() == Some(&stream))))
            }),
        }
    }

    pub fn fixture(path: &Path) -> Result<WireSource> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            EconError::InvalidInput(format!("wire fixture {}: {error}", path.display()))
        })?;
        Ok(WireSource::Fixture {
            lines: text
                .lines()
                .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
                .map(str::to_string)
                .collect(),
            index: 0,
        })
    }

    pub fn loopback(addr: &str, max_reconnects: u32, connect_timeout_ms: u64) -> WireSource {
        WireSource::Loopback {
            addr: addr.to_string(),
            stream: None,
            last_error: None,
            reconnects: 0,
            max_reconnects,
            connect_timeout_ms,
            subscribe: None,
            public: false,
        }
    }

    /// Real public-market TCP feed path: connect to a newline-delimited JSON market feed,
    /// write the declared subscribe document on every (re)connect, then decode the same
    /// frozen wire frames. This is the production connection/subscribe/reconnect path; it
    /// is **not** live-qualified by fixtures and the Reader reports that distinction.
    pub fn public_tcp(
        addr: &str,
        max_reconnects: u32,
        connect_timeout_ms: u64,
        subscribe: Option<String>,
    ) -> WireSource {
        WireSource::Loopback {
            addr: addr.to_string(),
            stream: None,
            last_error: None,
            reconnects: 0,
            max_reconnects,
            connect_timeout_ms,
            subscribe,
            public: true,
        }
    }

    /// Real public Binance WS (Spot/Perp) + REST snapshot/rules source (read-only).
    pub fn public_ws(
        endpoints: BinancePublicEndpoints,
        max_reconnects: u32,
        read_timeout_ms: u64,
        snapshot_depth: u32,
    ) -> WireSource {
        WireSource::PublicWs {
            endpoints: Box::new(endpoints),
            client: BinanceHttpClient::new(read_timeout_ms.max(5_000)),
            session: None,
            last_received: 0,
            pending: VecDeque::new(),
            reconnects: 0,
            max_reconnects,
            read_timeout_ms,
            snapshot_depth,
            rules: None,
            rest_snapshots: 0,
            ws_messages: 0,
            last_snapshot_digest: None,
            last_snapshot_bids: 0,
            last_snapshot_asks: 0,
            last_error: None,
            backoff_ms: 500,
            reconnect_attempt: 0,
            retry_not_before: None,
        }
    }

    /// Whether this source is a real public-market endpoint (as opposed to a fixture).
    pub fn is_public(&self) -> bool {
        match self {
            WireSource::Fixture { .. } => false,
            WireSource::Loopback { public, .. } => *public,
            WireSource::PublicWs { .. } => true,
        }
    }

    /// True for the real WebSocket transport (distinct from the controlled TCP relay).
    pub fn is_public_ws(&self) -> bool {
        matches!(self, WireSource::PublicWs { .. })
    }

    /// True while the real public WS source is inside a bounded reconnect/backoff wait
    /// (no live session; a retry deadline is scheduled).
    pub(crate) fn is_ws_reconnect_waiting(&self) -> bool {
        matches!(
            self,
            WireSource::PublicWs {
                session: None,
                retry_not_before: Some(_),
                ..
            }
        )
    }

    /// Honest transport identity reported with every capability/report.
    pub fn transport(&self) -> &'static str {
        match self {
            WireSource::Fixture { .. } => "fixture",
            WireSource::Loopback { public: false, .. } => "controlled-loopback-fixture",
            WireSource::Loopback { public: true, .. } => "public-tcp-relay",
            WireSource::PublicWs { endpoints, session, .. } => match session {
                _ if endpoints.is_local() => endpoints.transport(),
                Some(sockets) => match sockets.routes.as_slice() {
                    [route, remaining @ ..] if remaining.iter().all(|other| other == route) => route,
                    _ => "public-ws-mixed-route",
                },
                None => "public-ws-disconnected",
            },
        }
    }

    /// Continuous connection/sequence/snapshot/REST accounting (never a capability claim).
    pub fn transport_report(&self) -> Json {
        match self {
            WireSource::PublicWs {
                endpoints,
                client,
                session,
                reconnects,
                rules,
                rest_snapshots,
                snapshot_depth,
                ws_messages,
                last_snapshot_digest,
                last_snapshot_bids,
                last_snapshot_asks,
                last_error,
                backoff_ms,
                reconnect_attempt,
                retry_not_before,
                ..
            } => Json::object()
                .set("transport", Json::str(self.transport()))
                .set("endpoints", endpoints.to_json().set("transport", Json::str(self.transport())))
                .set("ws_routes", Json::array(session.as_ref().map(|sockets|
                    sockets.routes.iter().copied().map(Json::str).collect()).unwrap_or_default()))
                .set("reconnects", Json::int(*reconnects as i64))
                .set("reconnect_attempt", Json::int(*reconnect_attempt as i64))
                .set("reconnect_base_backoff_ms", Json::int(*backoff_ms as i64))
                .set("reconnect_retry_in_ms", Json::int(match retry_not_before {
                    Some(not_before) => not_before
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(i64::MAX as u128) as i64,
                    None => 0,
                }))
                .set("rest_snapshots", Json::int(*rest_snapshots as i64))
                .set("snapshot_depth", Json::int(*snapshot_depth as i64))
                .set("last_snapshot_bid_levels", Json::int(*last_snapshot_bids as i64))
                .set("last_snapshot_ask_levels", Json::int(*last_snapshot_asks as i64))
                .set("ws_messages", Json::int(*ws_messages as i64))
                .set("http", client.report().to_json())
                .set(
                    "rules",
                    match rules {
                        Some(rules) => rules.to_json(),
                        None => Json::Null,
                    },
                )
                .set(
                    "rules_digest",
                    match rules {
                        Some(rules) => Json::str(rules.digest().hex()),
                        None => Json::Null,
                    },
                )
                .set(
                    "rest_snapshot_digest",
                    match last_snapshot_digest {
                        Some(digest) => Json::str(digest.clone()),
                        None => Json::Null,
                    },
                )
                .set(
                    "last_error",
                    match last_error {
                        Some(error) => Json::str(error.clone()),
                        None => Json::Null,
                    },
                ),
            WireSource::Loopback { last_error, .. } => Json::object()
                .set("transport", Json::str(self.transport()))
                .set("last_error", last_error.as_ref().map_or(Json::Null, Json::str))
                .set("live_public_qualified", Json::Bool(false)),
            WireSource::Fixture { .. } => Json::object()
                .set("transport", Json::str(self.transport()))
                .set("live_public_qualified", Json::Bool(false)),
        }
    }

    /// Fetch one fresh REST depth snapshot for the documented snapshot-bridge, validate it
    /// against the real exchange symbol filters and return it as a wire frame.
    fn public_ws_fetch_snapshot(&mut self) -> Result<String> {
        let (
            endpoints,
            client,
            rules,
            snapshot_depth,
            rest_snapshots,
            last_snapshot_digest,
            last_error,
        ) = match self {
            WireSource::PublicWs {
                endpoints,
                client,
                rules,
                snapshot_depth,
                rest_snapshots,
                last_snapshot_digest,
                last_error,
                ..
            } => (
                endpoints.clone(),
                client,
                rules,
                *snapshot_depth,
                rest_snapshots,
                last_snapshot_digest,
                last_error,
            ),
            _ => {
                return Err(EconError::InvalidInput(
                    "public WS snapshot requested on a non-WS source".into(),
                ))
            }
        };
        let url = endpoints.depth_url(snapshot_depth.max(1));
        let text=client.get_text(&url).inspect_err(|error| *last_error=Some(error.to_string()))?;
        let value=Json::parse(&text)?;
        let bids = levels_from_wire(value.get("bids"))?;
        let asks = levels_from_wire(value.get("asks"))?;
        if let Some(rules) = rules.as_ref() {
            rules.validate_levels(&bids, &asks)?;
        }
        *rest_snapshots += 1;
        *last_snapshot_digest = Some(Digest::of_json(&value).hex());
        Ok(text)
    }

    /// Public method used by the adapter's controlled re-snapshot: fetch a fresh real REST
    /// snapshot (same documented bridge source) instead of resending a stale template.
    pub fn public_ws_snapshot_frame(&mut self) -> Result<String> {
        self.public_ws_fetch_snapshot()
    }

    /// Build an independent snapshot-fetch specification for the Reader's asynchronous
    /// candidate refresh. This borrows only immutable config (no WS session, no book).
    pub fn snapshot_fetch_spec(&self) -> Option<SnapshotFetchSpec> {
        match self {
            WireSource::PublicWs {
                endpoints,
                client,
                rules,
                snapshot_depth,
                ..
            } => Some(SnapshotFetchSpec {
                url: endpoints.depth_url(*snapshot_depth),
                timeout_ms: client.timeout_ms,
                protocol: endpoints.protocol,
                instrument: endpoints.instrument.clone(),
                snapshot_depth: *snapshot_depth,
                rules: rules.clone(),
                generation: 0,
            }),
            _ => None,
        }
    }

    /// Next frame for the real public WS source: on every (re)connect open the WS first, then
    /// fetch the REST snapshot/rules and inject the snapshot as the first frame (the
    /// documented buffer-during-snapshot-bridge). Declared reconnect budget is honoured.
    fn next_public_ws_frame(&mut self) -> Result<Option<String>> {
        loop {
            if let WireSource::PublicWs { pending, .. } = self {
                if let Some(frame) = pending.pop_front() {
                    return Ok(Some(frame));
                }
            }
            let needs_connect = matches!(
                self,
                WireSource::PublicWs { session: None, .. }
            );
            if needs_connect {
                let (endpoints, max_reconnects, reconnects, read_timeout_ms) =
                    match self {
                        WireSource::PublicWs {
                            endpoints,
                            max_reconnects,
                            reconnects,
                            read_timeout_ms,
                            ..
                        } => (
                            endpoints.clone(),
                            *max_reconnects,
                            *reconnects,
                            *read_timeout_ms,
                        ),
                        _ => unreachable!("checked above"),
                    };
                if reconnects > max_reconnects && max_reconnects != u32::MAX {
                    return Ok(None);
                }
                // Bounded exponential+jitter backoff before every reconnect attempt:
                // a clean close or refused connect can never become a spin loop, and
                // the wait is sliced so this pump stays bounded/interruption-responsive.
                while !self.wait_ws_retry(WS_RECONNECT_SLEEP_SLICE) {}
                let connect = MarketSockets::connect(&endpoints, read_timeout_ms);
                let session = match connect {
                    Ok(session) => session,
                    Err(error) => {
                        let attempts = reconnects.saturating_add(1);
                        if let WireSource::PublicWs {
                            reconnects,
                            last_error,
                            ..
                        } = self
                        {
                            *reconnects = attempts;
                            *last_error = Some(format!("{error}"));
                        }
                        if attempts > max_reconnects && max_reconnects != u32::MAX {
                            // Declared reconnect budget exhausted: end the feed honestly (the
                            // Reader reports the exact reconnect/last-error facts) instead of
                            // retrying forever or fabricating data.
                            return Ok(None);
                        }
                        self.schedule_ws_reconnect();
                        continue;
                    }
                };
                // A real session exists: the reconnect backoff state is cleared only here.
                self.clear_ws_retry();
                // Rules are capability data: fetch once, never invent them.
                let needs_rules = matches!(self, WireSource::PublicWs { rules: None, .. });
                if needs_rules {
                    let url = endpoints.exchange_info_url();
                    let fetched = match self {
                        WireSource::PublicWs { client, .. } => client.get_json(&url),
                        _ => unreachable!("checked above"),
                    };
                    match fetched {
                        Ok(value) => match parse_symbol_rules(
                            endpoints.protocol,
                            &value,
                            &endpoints.instrument,
                        ) {
                            Ok(rules) => {
                                if let WireSource::PublicWs { rules: slot, .. } = self {
                                    *slot = Some(rules);
                                }
                            }
                            Err(error) => {
                                if let WireSource::PublicWs { last_error, .. } = self {
                                    *last_error = Some(format!("{error}"));
                                }
                                return Err(error);
                            }
                        },
                        Err(error) => {
                            if let WireSource::PublicWs { last_error, .. } = self {
                                *last_error = Some(format!("{error}"));
                            }
                            return Err(error);
                        }
                    }
                }
                // A fresh REST snapshot is fetched while the WS connection is already open, so
                // events arriving during the fetch remain buffered by the stream.
                let snapshot = self.public_ws_fetch_snapshot()?;
                if let WireSource::PublicWs {
                    session: slot,
                    reconnects,
                    pending,
                    ..
                } = self
                {
                    *slot = Some(session);
                    *reconnects = reconnects.saturating_add(1);
                    pending.push_back(snapshot);
                    if let WireSource::PublicWs {last_received,..}=self {*last_received=wall_ns();}
                }
                continue;
            }
            let read = match self {
                WireSource::PublicWs { session: Some(session), .. } => session.next_received(),
                _ => unreachable!("session ensured above"),
            };
            match read {
                Ok(Some((text, received))) => {
                    if let WireSource::PublicWs { ws_messages, last_received, .. } = self {
                        *last_received=received;
                        *ws_messages += 1;
                    }
                    return Ok(Some(text));
                }
                Ok(None) => {
                    // Clean close enters the same bounded backoff scheduler as a transport
                    // error: reconnecting immediately would hot-loop against a peer that
                    // accepts and closes the session.
                    self.on_ws_session_closed(Some("public WS session closed cleanly".into()));
                    continue;
                }
                Err(error) => {
                    self.on_ws_session_closed(Some(format!("{error}")));
                    continue;
                }
            }
        }
    }

    /// Idle-aware variant of the public WS frame pump. Connection setup, rules fetching and
    /// the initial REST snapshot remain blocking only at connect/reconnect boundaries; while
    /// the session is live a read timeout returns `Idle` so the Reader can schedule/observe an
    /// asynchronous depth refresh without waiting for another market frame.
    fn next_public_ws_frame_poll(&mut self, idle: Duration) -> Result<FrameStep> {
        loop {
            if let WireSource::PublicWs { pending, .. } = self {
                if let Some(frame) = pending.pop_front() {
                    return Ok(FrameStep::Frame(frame));
                }
            }
            let needs_connect = matches!(
                self,
                WireSource::PublicWs { session: None, .. }
            );
            if needs_connect {
                let (endpoints, max_reconnects, reconnects, read_timeout_ms) =
                    match self {
                        WireSource::PublicWs {
                            endpoints,
                            max_reconnects,
                            reconnects,
                            read_timeout_ms,
                            ..
                        } => (
                            endpoints.clone(),
                            *max_reconnects,
                            *reconnects,
                            *read_timeout_ms,
                        ),
                        _ => unreachable!("checked above"),
                    };
                if reconnects > max_reconnects && max_reconnects != u32::MAX {
                    return Ok(FrameStep::Closed);
                }
                // Bounded exponential+jitter reconnect gate. One bounded wait per poll call
                // (never a spin loop); an idle poll then yields to the Reader's maintenance
                // path instead of holding the pump.
                if !self.wait_ws_retry(idle) {
                    return Ok(FrameStep::Idle);
                }
                let connect = MarketSockets::connect(&endpoints, read_timeout_ms);
                let session = match connect {
                    Ok(session) => session,
                    Err(error) => {
                        let attempts = reconnects.saturating_add(1);
                        if let WireSource::PublicWs { reconnects, last_error, .. } = self {
                            *reconnects = attempts;
                            *last_error = Some(format!("{error}"));
                        }
                        if attempts > max_reconnects && max_reconnects != u32::MAX {
                            return Ok(FrameStep::Closed);
                        }
                        self.schedule_ws_reconnect();
                        continue;
                    }
                };
                // A real session exists: the reconnect backoff state is cleared only here.
                self.clear_ws_retry();
                let needs_rules = matches!(self, WireSource::PublicWs { rules: None, .. });
                if needs_rules {
                    let url = endpoints.exchange_info_url();
                    let fetched = match self {
                        WireSource::PublicWs { client, .. } => client.get_json(&url),
                        _ => unreachable!("checked above"),
                    };
                    match fetched {
                        Ok(value) => match parse_symbol_rules(
                            endpoints.protocol,
                            &value,
                            &endpoints.instrument,
                        ) {
                            Ok(rules) => {
                                if let WireSource::PublicWs { rules: slot, .. } = self {
                                    *slot = Some(rules);
                                }
                            }
                            Err(error) => {
                                if let WireSource::PublicWs { last_error, .. } = self {
                                    *last_error = Some(format!("{error}"));
                                }
                                return Err(error);
                            }
                        },
                        Err(error) => {
                            if let WireSource::PublicWs { last_error, .. } = self {
                                *last_error = Some(format!("{error}"));
                            }
                            return Err(error);
                        }
                    }
                }
                let snapshot = self.public_ws_fetch_snapshot()?;
                if let WireSource::PublicWs { session: slot, reconnects, pending, .. } = self {
                    *slot = Some(session);
                    *reconnects = reconnects.saturating_add(1);
                    pending.push_back(snapshot);
                    if let WireSource::PublicWs { last_received, .. } = self { *last_received = wall_ns(); }
                }
                continue;
            }
            let read = match self {
                WireSource::PublicWs { session: Some(session), .. } => session.next_received_poll(idle),
                _ => unreachable!("session ensured above"),
            };
            match read {
                None => return Ok(FrameStep::Idle),
                Some(Ok(Some((text, received)))) => {
                    if let WireSource::PublicWs { ws_messages, last_received, .. } = self {
                        *last_received = received;
                        *ws_messages += 1;
                    }
                    return Ok(FrameStep::Frame(text));
                }
                Some(Ok(None)) => {
                    // Clean close enters the bounded exponential+jitter scheduler; an
                    // immediate reconnect would hot-loop against a peer that closes.
                    self.on_ws_session_closed(Some("public WS session closed cleanly".into()));
                    continue;
                }
                Some(Err(error)) => {
                    self.on_ws_session_closed(Some(format!("{error}")));
                    continue;
                }
            }
        }
    }

    /// Next raw frame; `None` = controlled end of feed. A loopback disconnect reconnects
    /// and bumps the source generation (the adapter observes `reconnects()`).
    pub fn next_frame(&mut self) -> Result<Option<String>> {
        match self {
            WireSource::Fixture { lines, index } => {
                if *index >= lines.len() {
                    return Ok(None);
                }
                let line = lines[*index].clone();
                *index += 1;
                Ok(Some(line))
            }
            WireSource::Loopback { .. } => self.next_loopback_frame(),
            WireSource::PublicWs { .. } => self.next_public_ws_frame(),
        }
    }

    /// Idle-aware frame step; only the real public WebSocket source can return `Idle`.
    pub fn next_frame_poll(&mut self, idle: Duration) -> Result<FrameStep> {
        match self {
            WireSource::Fixture { .. } | WireSource::Loopback { .. } => Ok(match self.next_frame()? {
                Some(frame) => FrameStep::Frame(frame),
                None => FrameStep::Closed,
            }),
            WireSource::PublicWs { .. } => self.next_public_ws_frame_poll(idle),
        }
    }

    fn loopback_config(&self) -> (String, u32, u32, u64, Option<String>) {
        match self {
            WireSource::Loopback {
                addr,
                reconnects,
                max_reconnects,
                connect_timeout_ms,
                subscribe,
                ..
            } => (
                addr.clone(),
                *reconnects,
                *max_reconnects,
                *connect_timeout_ms,
                subscribe.clone(),
            ),
            WireSource::Fixture { .. } | WireSource::PublicWs { .. } => {
                (String::new(), 0, 0, 0, None)
            }
        }
    }

    fn next_loopback_frame(&mut self) -> Result<Option<String>> {
        loop {
            let needs_connect = matches!(
                self,
                WireSource::Loopback { stream: None, .. }
            );
            if needs_connect {
                let (addr, reconnects, max_reconnects, connect_timeout_ms, subscribe) =
                    self.loopback_config();
                if reconnects > max_reconnects && max_reconnects != u32::MAX {
                    return Ok(None);
                }
                if reconnects > 0 {
                    thread::sleep(ws_reconnect_delay(reconnects, 50));
                }
                // A refused connection and a failed subscription consume the
                // same budget as a connection that later disconnects.
                let result = (|| -> std::io::Result<TcpStream> {
                    let mut socket = TcpStream::connect(addr.as_str())?;
                    let timeout = Some(Duration::from_millis(connect_timeout_ms.max(1)));
                    socket.set_read_timeout(timeout)?;
                    socket.set_write_timeout(timeout)?;
                    if let Some(document) = subscribe.as_deref() {
                        use std::io::Write;
                        socket.write_all(document.as_bytes())?;
                        if !document.ends_with('\n') {
                            socket.write_all(b"\n")?;
                        }
                        socket.flush()?;
                    }
                    Ok(socket)
                })();
                if let WireSource::Loopback { stream, reconnects, last_error, .. } = self {
                    *reconnects = reconnects.saturating_add(1);
                    match result {
                        Ok(socket) => *stream = Some(BufReader::new(socket)),
                        Err(error) => *last_error = Some(error.to_string()),
                    }
                }
                continue;
            }
            let read = if let WireSource::Loopback {
                stream: Some(reader),
                ..
            } = self
            {
                let mut line = String::new();
                let result = reader.read_line(&mut line);
                (result, line)
            } else {
                unreachable!("handler state checked above")
            };
            match read.0 {
                closed @ (Ok(0) | Err(_)) => {
                    if let WireSource::Loopback { stream, last_error, .. } = self {
                        *stream = None;
                        *last_error = Some(closed.err().map_or_else(|| "TCP feed closed".into(), |e| e.to_string()));
                    }
                }
                Ok(_) => {
                    let trimmed = read.1.trim_end_matches(['\r','\n']);
                    if trimmed.is_empty() {
                        continue;
                    }
                    return Ok(Some(trimmed.to_string()));
                }
            }
        }
    }

    fn retry_exhausted(&self) -> bool {
        match self {
            Self::PublicWs { max_reconnects, reconnects, session: None, .. }
            | Self::Loopback { max_reconnects, reconnects, stream: None, .. } =>
                *max_reconnects != u32::MAX && reconnects > max_reconnects,
            _ => false,
        }
    }

    fn reconnects(&self) -> u32 {
        match self {
            WireSource::Fixture { .. } => 0,
            WireSource::Loopback { reconnects, .. } => *reconnects,
            WireSource::PublicWs { reconnects, .. } => *reconnects,
        }
    }
}

/// Reader-owned authoritative copy-on-write book. All published cuts are pinned versions
/// of this state; no strategy or worker ever receives the mutable ladder.
pub struct CowBook {
    state: MarketState,
    version: u64,
    last_trade_price: Option<Price>,
    has_snapshot: bool,
}

impl Default for CowBook {
    fn default() -> Self {
        CowBook {
            state: MarketState::default(),
            version: 0,
            last_trade_price: None,
            has_snapshot: false,
        }
    }
}

impl CowBook {
    pub fn for_wire_protocol(protocol: Option<&str>) -> Self {
        if WireProtocol::parse(protocol.unwrap_or("binance-spot")).is_ok() {
            Self { state: MarketState::for_binance_reader(), ..Self::default() }
        } else {
            Self::default()
        }
    }

    /// Replace the book with a wire snapshot (reset) and pin it.
    pub fn apply_snapshot(&mut self, bids: &[Level], asks: &[Level]) -> Result<MarketVersion> {
        let rows = book_rows(bids, asks);
        self.state
            .apply_book_rows(&rows, true)
            .map_err(|reason| EconError::InvalidInput(format!("cow snapshot: {reason}")))?;
        self.has_snapshot = true;
        self.version += 1;
        Ok(self.state.pin_book_version())
    }

    /// Apply a wire delta to the live paged ladder and pin the exact new version.
    pub fn apply_delta(&mut self, bids: &[Level], asks: &[Level]) -> Result<MarketVersion> {
        if !self.has_snapshot {
            return Err(EconError::InvalidInput(
                "cow delta without an applied snapshot".into(),
            ));
        }
        let rows = book_rows(bids, asks);
        self.state
            .apply_book_rows(&rows, false)
            .map_err(|reason| EconError::InvalidInput(format!("cow delta: {reason}")))?;
        self.version += 1;
        Ok(self.state.pin_book_version())
    }

    pub fn set_last_trade_price(&mut self, price: Price) {
        self.last_trade_price = Some(price);
    }

    pub(crate) fn pinned_version(&self) -> MarketVersion { self.state.pin_book_version() }

    pub(crate) fn restore_refresh_state(&mut self, bids: &[Level], asks: &[Level],
        seed: [Option<i64>; 2], depth: [usize; 2]) -> Result<MarketVersion> {
        self.state.restore_binance_book(&book_rows(bids, asks), seed, depth)
            .map_err(|reason| EconError::InvalidInput(format!("cow refresh restore: {reason}")))?;
        self.has_snapshot = true;
        self.version += 1;
        Ok(self.state.pin_book_version())
    }

    pub fn last_trade_price(&self) -> Option<Price> {
        self.last_trade_price
    }

    pub fn has_snapshot(&self) -> bool {
        self.has_snapshot
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Build the bounded exact cut levels from a pinned version (best-first).
    pub fn cut_levels(version: &MarketVersion, depth: u32) -> (Vec<Level>, Vec<Level>) {
        let bids = version
            .top_book_levels(0, (depth as usize).min(version.certified_depth(0)))
            .into_iter()
            .map(|level| Level {
                price: Price::from_raw(level.price),
                qty: Qty::from_raw(level.quantity),
            })
            .collect();
        let asks = version
            .top_book_levels(1, (depth as usize).min(version.certified_depth(1)))
            .into_iter()
            .map(|level| Level {
                price: Price::from_raw(level.price),
                qty: Qty::from_raw(level.quantity),
            })
            .collect();
        (bids, asks)
    }

    pub fn best(version: &MarketVersion, side: u8) -> Option<BookLevel> {
        version.best_book_level(side)
    }

    /// Current certified depth per side (the leading levels for which no unobserved price can
    /// intervene). This is the sole conservative input to the active depth-refresh watermark.
    pub fn certified_depth(&self) -> (u32, u32) {
        let version = self.state.pin_book_version();
        (
            version.certified_depth(0).min(u32::MAX as usize) as u32,
            version.certified_depth(1).min(u32::MAX as usize) as u32,
        )
    }

    /// Exact compact levels from the current authoritative version (used to prove that a
    /// candidate snapshot agrees with the authority before atomic takeover).
    pub fn cut_levels_now(&self, depth: u32) -> (Vec<Level>, Vec<Level>) {
        let version = self.state.pin_book_version();
        CowBook::cut_levels(&version, depth)
    }
}

fn book_rows(bids: &[Level], asks: &[Level]) -> Vec<BookRow> {
    let mut rows = Vec::with_capacity(bids.len() + asks.len());
    for level in bids {
        if level.qty.is_positive() {
            rows.push(BookRow::bid(level.price.raw(), level.qty.raw()));
        } else {
            rows.push(BookRow::bid(level.price.raw(), 0));
        }
    }
    for level in asks {
        if level.qty.is_positive() {
            rows.push(BookRow::ask(level.price.raw(), level.qty.raw()));
        } else {
            rows.push(BookRow::ask(level.price.raw(), 0));
        }
    }
    rows
}

/// Gap-aware per-source sequencing/bridging state.
#[derive(Debug, Default, Clone)]
pub struct BridgeState {
    pub last_update_id: Option<u64>,
    /// Deltas applied since the current snapshot. USD-M docs (and the Spot equivalent) only
    /// require `pu` continuity from the second delta onwards: the first processed event after
    /// a snapshot is bridged by `U <= lastUpdateId+1 && u >= lastUpdateId`, not by `pu`.
    pub deltas_since_snapshot: u64,
    pub gaps: u64,
    pub duplicates: u64,
}

pub(crate) enum DepthBridgeStep { Apply, Duplicate, Gap(&'static str) }

/// Single bridge rule for authority and background candidates. For USD-M the
/// first u == snapshot ID is a valid overlap, not a duplicate.
pub(crate) fn depth_bridge_step(protocol: WireProtocol, last: Option<u64>, initial: bool,
    first_update_id: u64, last_update_id: u64, prev_update_id: Option<u64>) -> DepthBridgeStep {
    let perp = protocol == WireProtocol::BinanceUsdMPerp;
    let initial = perp && initial;
    match last {
        None => DepthBridgeStep::Gap("depth delta before snapshot"),
        Some(id) if last_update_id < id || (last_update_id == id && !initial) => DepthBridgeStep::Duplicate,
        Some(id) if initial && first_update_id > id => DepthBridgeStep::Gap("first perpetual delta does not overlap snapshot"),
        Some(id) if perp && !initial && prev_update_id != Some(id) => DepthBridgeStep::Gap("depth update bridge mismatch"),
        Some(id) if !perp && first_update_id > id.saturating_add(1) => DepthBridgeStep::Gap("depth update sequence gap"),
        _ => DepthBridgeStep::Apply,
    }
}

/// One raw depth delta observed while an asynchronous candidate snapshot is in flight. It is
/// kept only for the bounded candidate bridge; it is never published as a synthetic market
/// event and never becomes authoritative without sequence validation.
#[derive(Debug, Clone)]
pub struct RefreshDeltaRecord {
    pub first_update_id: u64,
    pub last_update_id: u64,
    pub prev_update_id: Option<u64>,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    pub occurred_ns: Option<i64>,
    pub generation: u64,
}

/// Validated REST depth snapshot fetched on the independent refresh path.
#[derive(Debug, Clone)]
pub struct SnapshotPayload {
    pub update_id: u64,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    pub occurred_ns: Option<i64>,
    pub snapshot_depth: u32,
    pub generation: u64,
    pub digest: String,
}

/// Bounded REST fetch failure facts (status/Retry-After drive the refresh backoff).
#[derive(Debug, Clone)]
pub struct SnapshotFetchError {
    pub status: Option<u16>,
    pub retry_after_ms: Option<u64>,
    pub detail: String,
}

/// Everything a refresh worker thread needs to fetch one candidate REST snapshot without
/// borrowing the Reader-owned adapter or its WebSocket session.
#[derive(Debug, Clone)]
pub struct SnapshotFetchSpec {
    pub url: String,
    pub timeout_ms: u64,
    pub protocol: WireProtocol,
    pub instrument: String,
    pub snapshot_depth: u32,
    pub rules: Option<SymbolRules>,
    pub generation: u64,
}

impl SnapshotFetchSpec {
    /// Each public snapshot attempt has its own Agent. Its caller can cancel a
    /// registered socket, and dropping an attempt never retires another request.
    pub(crate) fn new_agent(&self) -> std::result::Result<ureq::Agent, SnapshotFetchError> {
        let builder = ureq::config::Config::builder()
            .timeout_global(Some(Duration::from_millis(self.timeout_ms.max(1))))
            .http_status_as_error(false)
            // The public REST snapshot fetch denies redirects: a followed 3xx could target
            // a different host, change proxy/TLS identity and outlive the request deadline.
            // The 3xx status is returned as data (http_status_as_error=false) and never
            // retried as a redirect by this client.
            .max_redirects(0);
        let builder = if self.url.starts_with("https://") && std::env::var_os("MYRMEON_EXCHANGE_PROXY").is_some() {
            let proxy = crate::exchange_network::http_proxy().map_err(|error| SnapshotFetchError {
                status: None, retry_after_ms: None, detail: format!("snapshot proxy: {error}"),
            })?;
            builder.proxy(proxy)
        } else { builder };
        Ok(ureq::Agent::with_parts(
            builder.build(),
            ureq::unversioned::transport::DefaultConnector::default(),
            crate::exchange_network::BoundedHttpResolver,
        ))
    }

    pub fn fetch(&self) -> std::result::Result<SnapshotPayload, SnapshotFetchError> {
        self.fetch_with_agent(&self.new_agent()?)
    }

    pub(crate) fn fetch_with_agent(&self, agent: &ureq::Agent) -> std::result::Result<SnapshotPayload, SnapshotFetchError> {
        let mut response = match agent
            .get(&self.url)
            .header("User-Agent", "myrmeon-c-reader/2.1 (read-only public market data)")
            .call()
        {
            Ok(response) => response,
            Err(error) => {
                return Err(SnapshotFetchError {
                    status: None,
                    retry_after_ms: None,
                    detail: format!("snapshot GET failed: {error}"),
                })
            }
        };
        let status = response.status().as_u16();
        let retry_after_ms = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u64>().ok())
            .map(|seconds| seconds.saturating_mul(1_000));
        if status != 200 {
            // The Retry-After floor is available in the headers. This per-attempt
            // connection can be dropped immediately, even if the body stalls.
            return Err(SnapshotFetchError {
                status: Some(status),
                retry_after_ms,
                detail: format!("snapshot HTTP status {status}"),
            });
        }
        let text = match response.body_mut().read_to_string() {
            Ok(text) => text,
            Err(error) => {
                return Err(SnapshotFetchError {
                    status: Some(status),
                    retry_after_ms,
                    detail: format!("snapshot body failed: {error}"),
                })
            }
        };
        let value = match Json::parse(&text) {
            Ok(value) => value,
            Err(error) => {
                return Err(SnapshotFetchError {
                    status: Some(status),
                    retry_after_ms,
                    detail: format!("snapshot body is not JSON: {error}"),
                })
            }
        };
        let update_id = match value.uint_field("lastUpdateId") {
            Ok(update_id) => update_id,
            Err(error) => {
                return Err(SnapshotFetchError {
                    status: Some(status),
                    retry_after_ms,
                    detail: format!("snapshot lastUpdateId: {error}"),
                })
            }
        };
        let bids = match levels_from_wire(value.get("bids")) {
            Ok(levels) => levels,
            Err(error) => {
                return Err(SnapshotFetchError {
                    status: Some(status),
                    retry_after_ms,
                    detail: format!("snapshot bids: {error}"),
                })
            }
        };
        let asks = match levels_from_wire(value.get("asks")) {
            Ok(levels) => levels,
            Err(error) => {
                return Err(SnapshotFetchError {
                    status: Some(status),
                    retry_after_ms,
                    detail: format!("snapshot asks: {error}"),
                })
            }
        };
        if let Some(rules) = self.rules.as_ref() {
            if let Err(error) = rules.validate_levels(&bids, &asks) {
                return Err(SnapshotFetchError {
                    status: Some(status),
                    retry_after_ms,
                    detail: format!("snapshot rules: {error}"),
                });
            }
        }
        let digest = Digest::of_json(&value).hex();
        Ok(SnapshotPayload {
            update_id,
            bids,
            asks,
            occurred_ns: Some(wall_ns()),
            snapshot_depth: self.snapshot_depth,
            generation: self.generation,
            digest,
        })
    }
}

/// One feed-read step used by the Reader's idle-aware refresh scheduler.
#[derive(Debug)]
pub enum FrameStep {
    Frame(String),
    Idle,
    Closed,
}

/// Result of sequencing one decoded message.
#[derive(Debug, Clone)]
pub enum Sequenced {
    Event(NormalizedMarketEvent),
    Gap(NormalizedMarketEvent),
    Duplicate,
    Nothing,
}

/// Controlled Binance wire adapter implementing the frozen `MarketDataAdapter` trait.
pub struct BinanceWireAdapter {
    timeline: myrmeon_core::time::TimelineId,
    protocol: WireProtocol,
    capability: AdapterCapability,
    bindings: Vec<SourceBinding>,
    source: WireSource,
    bridge: BridgeState,
    sequence: u64,
    generation: u64,
    generation_offset: u64,
    receive_delay_ns: i64,
    received: Option<i64>,
    raw_sink: Option<RawInput>,
    snapshot_template: Option<WireMessage>,
    pending: VecDeque<NormalizedMarketEvent>,
    decoded_messages: u64,
    /// Last visible market-event time produced by this adapter. A timestamp-less REST
    /// snapshot (the documented Binance snapshot shape has no `E`/`T`) is received after the
    /// gap it repairs; falling back to the previous event time keeps it causally after that
    /// gap instead of fabricating time zero. Public transports still use their real local
    /// receipt time.
    last_event_available_ns: i64,
    /// Bounded raw delta history recorded only while an asynchronous candidate snapshot is
    /// being bridged. It is drained by the Reader and never published directly.
    refresh_recording: bool,
    refresh_capacity: usize,
    refresh_overflow: bool,
    refresh_invalidated: bool,
    refresh_history: VecDeque<RefreshDeltaRecord>,
}

impl BinanceWireAdapter {
    pub fn fixture(
        protocol: WireProtocol,
        instrument: &str,
        authorized_scope: &str,
        required_depth: u32,
        path: &Path,
    ) -> Result<BinanceWireAdapter> {
        BinanceWireAdapter::new(
            protocol,
            instrument,
            authorized_scope,
            required_depth,
            WireSource::fixture(path)?,
            0,
            1,
        )
    }

    pub fn loopback(
        protocol: WireProtocol,
        instrument: &str,
        authorized_scope: &str,
        required_depth: u32,
        addr: &str,
        max_reconnects: u32,
        receive_delay_ns: i64,
    ) -> Result<BinanceWireAdapter> {
        BinanceWireAdapter::new(
            protocol,
            instrument,
            authorized_scope,
            required_depth,
            WireSource::loopback(addr, max_reconnects, 500),
            receive_delay_ns,
            1,
        )
    }

    /// Real public-market TCP feed adapter: connects to a configured public JSONL feed,
    /// subscribes the declared channels on every (re)connect, decodes the same frozen wire
    /// frames and keeps source generation/sequence continuity. The fixture and loopback
    /// constructors remain deterministic test drivers; this path is not claimed as
    /// live-qualified by them.
    pub fn public_tcp(
        protocol: WireProtocol,
        instrument: &str,
        authorized_scope: &str,
        required_depth: u32,
        addr: &str,
        max_reconnects: u32,
        receive_delay_ns: i64,
        subscribe: Option<String>,
    ) -> Result<BinanceWireAdapter> {
        BinanceWireAdapter::new(
            protocol,
            instrument,
            authorized_scope,
            required_depth,
            WireSource::public_tcp(addr, max_reconnects, 500, subscribe),
            receive_delay_ns,
            1,
        )
    }

    /// Real public Binance Spot / USD-M Perp WebSocket feed + REST snapshot/rules
    /// (read-only public endpoints; the transport is tungstenite WS + rustls and ureq HTTPS).
    /// `required_depth` is the declared compact publication depth; `snapshot_depth` is the
    /// validated initial REST book depth used for internal reconstruction. They are distinct:
    /// a deep internal book is published only as the configured compact cut.
    pub fn public_ws(
        protocol: WireProtocol,
        instrument: &str,
        authorized_scope: &str,
        required_depth: u32,
        snapshot_depth: u32,
        ws_url: Option<&str>,
        rest_base: Option<&str>,
        max_reconnects: u32,
        extra_streams: Option<String>,
    ) -> Result<BinanceWireAdapter> {
        let snapshot_depth = validate_snapshot_depth(protocol, snapshot_depth)?;
        let endpoints = BinancePublicEndpoints::from_config(
            protocol,
            instrument,
            ws_url,
            rest_base,
            extra_streams.as_deref(),
        )?;
        BinanceWireAdapter::new(
            protocol,
            instrument,
            authorized_scope,
            required_depth,
            WireSource::public_ws(
                endpoints,
                max_reconnects,
                15_000,
                snapshot_depth,
            ),
            0,
            1,
        )
    }

    /// Whether this adapter was configured with a real public-market endpoint path.
    pub fn is_public_feed(&self) -> bool {
        self.source.is_public()
    }

    /// True while the real public WS source is inside a bounded reconnect wait (no live
    /// session). The Reader uses this to pause new actionable refresh attempts from a state
    /// whose candidate is already invalid, while still polling for control/outbox work.
    pub fn is_reconnect_waiting(&self) -> bool {
        self.source.is_ws_reconnect_waiting()
    }

    /// Honest transport identity of this adapter ("public-ws-tls-direct",
    /// "controlled-ws-http-fixture", "public-tcp-relay", "controlled-loopback-fixture",
    /// "fixture").
    pub fn transport(&self) -> &'static str {
        self.source.transport()
    }

    /// Full transport/snapshot/rules accounting for the Reader report and evidence.
    pub fn transport_metrics(&self) -> Json {
        // The bridge continuity counters stay at the top level (the historical
        // `report["bridge"]["gaps"]` path is a frozen acceptance/report shape); the transport
        // source facts are nested under `transport_report` so nothing is silently renamed.
        let mut report = self.bridge_metrics();
        report = report
            .set("transport", Json::str(self.transport()))
            .set("transport_report", self.source.transport_report())
            .set("connection_attempts", Json::int(self.source.reconnects() as i64))
            .set("retry_exhausted", Json::Bool(self.source.retry_exhausted()))
            .set("docs_revision", Json::str(BINANCE_DOCS_REVISION))
            .set("protocol", Json::str(self.protocol.as_str()))
            .set("rules_version", Json::str(RULES_VERSION));
        report
    }

    /// Current source generation (1 until a reconnect bumps it).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Gap/duplicate/sequence continuity facts for reports (never fabricated valid data).
    pub fn bridge_metrics(&self) -> Json {
        Json::object()
            .set(
                "last_update_id",
                match self.bridge.last_update_id {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set("gaps", Json::int(self.bridge.gaps as i64))
            .set("duplicates", Json::int(self.bridge.duplicates as i64))
            .set(
                "deltas_since_snapshot",
                Json::int(self.bridge.deltas_since_snapshot as i64),
            )
            .set("reconnects", Json::int(self.reconnects() as i64))
            .set("generation", Json::int(self.generation as i64))
            .set("decoded_messages", Json::int(self.decoded_messages as i64))
    }

    pub fn new(
        protocol: WireProtocol,
        instrument: &str,
        authorized_scope: &str,
        required_depth: u32,
        source: WireSource,
        receive_delay_ns: i64,
        source_generation: u64,
    ) -> Result<BinanceWireAdapter> {
        let mut capability = capability(protocol, required_depth)?;
        let mut bindings = source_bindings(protocol, instrument, authorized_scope, required_depth)?;
        if protocol == WireProtocol::BinanceSpot && !source.provides_individual_trades(instrument) {
            capability.channels.retain(|channel| *channel != ChannelKind::IndividualTrade);
            bindings.retain(|binding| binding.channel != ChannelKind::IndividualTrade);
        }
        Ok(BinanceWireAdapter {
            timeline:myrmeon_core::time::TimelineId::new("wire")?,
            protocol,
            capability,
            bindings,
            source,
            bridge: BridgeState::default(),
            sequence: 0,
            generation: source_generation.max(1),
            generation_offset: source_generation.saturating_sub(1),
            receive_delay_ns,
            received:None,
            raw_sink:None,
            snapshot_template: None,
            pending: VecDeque::new(),
            decoded_messages: 0,
            last_event_available_ns: 0,
            refresh_recording: false,
            refresh_capacity: 0,
            refresh_overflow: false,
            refresh_invalidated: false,
            refresh_history: VecDeque::new(),
        })
    }

    pub fn is_public_ws_source(&self)->bool {self.source.is_public_ws()}

    pub fn set_timeline(&mut self,timeline:myrmeon_core::time::TimelineId) {self.timeline=timeline;}

    pub(crate) fn set_source_generation(&mut self, initial: u64) {
        self.generation = initial.max(1);
        self.generation_offset = self.generation - 1;
    }

    pub fn bridge(&self) -> &BridgeState {
        &self.bridge
    }

    /// The bridge may have decoded multiple typed events from a single wire
    /// frame. Take over only after the Reader has consumed that entire batch.
    pub(crate) fn refresh_authority_boundary(&self) -> Option<u64> {
        if self.pending.is_empty() { self.bridge.last_update_id } else { None }
    }

    pub fn reconnects(&self) -> u32 {
        self.source.reconnects()
    }

    pub fn decoded_messages(&self) -> u64 {
        self.decoded_messages
    }

    /// Begin bounded raw-delta retention for one in-flight candidate refresh.
    pub fn start_refresh_recording(&mut self, capacity: usize) {
        self.refresh_recording = true;
        self.refresh_capacity = capacity.max(1);
        self.refresh_overflow = false;
        self.refresh_invalidated = false;
        self.refresh_history.clear();
    }

    pub fn stop_refresh_recording(&mut self) {
        self.refresh_recording = false;
        self.refresh_capacity = 0;
        self.refresh_history.clear();
        self.refresh_overflow = false;
        self.refresh_invalidated = false;
    }

    /// Drain the raw deltas observed since the last drain. Returns `(records, overflow,
    /// invalidated)`; `invalidated` is set when a sequence gap or transport reconnect occurred
    /// while the candidate was in flight.
    pub fn drain_refresh_history(&mut self) -> (Vec<RefreshDeltaRecord>, bool, bool) {
        let records: Vec<RefreshDeltaRecord> = self.refresh_history.drain(..).collect();
        (records, self.refresh_overflow, self.refresh_invalidated)
    }

    /// Snapshot fetch request for the independent candidate-refresh thread. `None` for
    /// non-public-WS sources or protocols without a REST depth bridge.
    pub fn snapshot_fetch_spec(&self) -> Option<SnapshotFetchSpec> {
        let mut spec = self.source.snapshot_fetch_spec()?;
        spec.generation = self.generation;
        Some(spec)
    }

    pub(crate) fn note_refresh_visibility(&mut self, available_ns: i64) {
        self.last_event_available_ns = self.last_event_available_ns.max(available_ns);
    }

    fn binding_for(&self, channel: ChannelKind) -> Result<&SourceBinding> {
        self.bindings
            .iter()
            .find(|binding| binding.channel == channel)
            .ok_or(EconError::Unsupported(
                "protocol capability does not declare this channel",
            ))
    }

    fn make_event(
        &mut self,
        binding: &SourceBinding,
        payload: MarketPayload,
        occurrence: String,
        occurred_ns: Option<i64>,
        continuity: Continuity,
    ) -> NormalizedMarketEvent {
        self.sequence += 1;
        let fallback_ns = self.last_event_available_ns;
        let received_ns = self
            .received
            .unwrap_or_else(|| occurred_ns.unwrap_or(fallback_ns).saturating_add(self.receive_delay_ns));
        let available_ns = if self.received.is_some() && self.is_public_ws_source() {
            wall_ns().max(received_ns).max(self.last_event_available_ns.saturating_add(1))
        } else { self.received.map(|_|wall_ns()).unwrap_or(received_ns) };
        let event = NormalizedMarketEvent {
            binding: binding.clone(),
            kind: binding.channel,
            schema_version: binding.schema_version.clone(),
            native_occurrence_id: occurrence,
            source_sequence: self.sequence,
            source_generation: self.generation,
            occurred_at_ns: occurred_ns,
            received_at_ns: received_ns,
            available_at_ns: available_ns,
            logical_time: LogicalTime::new(self.timeline.clone(),occurred_ns.unwrap_or(received_ns)),
            provenance: format!("{}:wire/1", self.protocol.as_str()),
            rules_version: RULES_VERSION.to_string(),
            continuity,
            payload,
        };
        self.last_event_available_ns = event.available_at_ns;
        event
    }

    /// Sequence one decoded message into zero or more events (gap/duplicate marked).
    pub fn sequence_message(&mut self, message: WireMessage) -> Result<Vec<Sequenced>> {
        match message {
            WireMessage::Snapshot {
                update_id,
                bids,
                asks,
                occurred_ns,
            } => {
                let binding = self
                    .binding_for(ChannelKind::BookSnapshot)?
                    .clone();
                self.bridge.last_update_id = Some(update_id);
                self.bridge.deltas_since_snapshot = 0;
                if let WireSource::PublicWs {
                    last_snapshot_bids,
                    last_snapshot_asks,
                    ..
                } = &mut self.source
                {
                    *last_snapshot_bids = bids.len().min(u32::MAX as usize) as u32;
                    *last_snapshot_asks = asks.len().min(u32::MAX as usize) as u32;
                }
                self.snapshot_template = Some(WireMessage::Snapshot {
                    update_id,
                    bids: bids.clone(),
                    asks: asks.clone(),
                    occurred_ns,
                });
                let event = self.make_event(
                    &binding,
                    MarketPayload::Book {
                        image: None,
                        is_snapshot: true,
                        bids,
                        asks,
                        update_id: Some(update_id),
                    },
                    format!("snapshot:{update_id}"),
                    occurred_ns,
                    Continuity::complete(),
                );
                Ok(vec![Sequenced::Event(event)])
            }
            WireMessage::Delta {
                first_update_id,
                last_update_id,
                prev_update_id,
                bids,
                asks,
                occurred_ns,
            } => {
                let binding = self.binding_for(ChannelKind::BookDelta)?.clone();
                let last = self.bridge.last_update_id;
                // Continuity differs per official protocol rule:
                //  * Spot: a new event must overlap or follow the previous event's u+1.
                //  * USD-M: the first event after the snapshot is bridged by U/u overlap; every
                //    subsequent event must have `pu` == the previous event's `u`. Within one
                //    diff-depth push `U` may jump far beyond `prev_u+1` (a burst of book
                //    changes), so the Spot U+1 rule must NOT be applied to later perp deltas.
                let gap_reason = match depth_bridge_step(self.protocol, last, self.bridge.deltas_since_snapshot == 0,
                    first_update_id, last_update_id, prev_update_id) {
                    DepthBridgeStep::Duplicate => { self.bridge.duplicates += 1; return Ok(vec![Sequenced::Duplicate]); }
                    DepthBridgeStep::Gap(reason) => Some(reason.to_owned()),
                    DepthBridgeStep::Apply => None,
                };
                if let Some(reason) = gap_reason {
                    self.bridge.last_update_id=None;
                    self.bridge.gaps += 1;
                    let event = self.make_event(
                        &binding,
                        MarketPayload::Book {
                            image: None,
                            is_snapshot: false,
                            bids,
                            asks,
                            update_id: Some(last_update_id),
                        },
                        format!("depth-gap:{first_update_id}-{last_update_id}"),
                        occurred_ns,
                        Continuity {
                            status: QualityStatus::Gap,
                            reason,
                        },
                    );
                    return Ok(vec![Sequenced::Gap(event)]);
                }
                self.bridge.last_update_id = Some(last_update_id);
                self.bridge.deltas_since_snapshot += 1;
                if self.refresh_recording {
                    if self.refresh_history.len() >= self.refresh_capacity {
                        self.refresh_overflow = true;
                    } else {
                        self.refresh_history.push_back(RefreshDeltaRecord {
                            first_update_id,
                            last_update_id,
                            prev_update_id,
                            bids: bids.clone(),
                            asks: asks.clone(),
                            occurred_ns,
                            generation: self.generation,
                        });
                    }
                }
                let event = self.make_event(
                    &binding,
                    MarketPayload::Book {
                        image: None,
                        is_snapshot: false,
                        bids,
                        asks,
                        update_id: Some(last_update_id),
                    },
                    format!("depth:{last_update_id}"),
                    occurred_ns,
                    Continuity::complete(),
                );
                Ok(vec![Sequenced::Event(event)])
            }
            WireMessage::Trade {
                native_id,
                payload,
                occurred_ns,
            } => {
                let binding = self.binding_for(payload.channel())?.clone();
                // Keep the previously issued identity for the default aggregate stream:
                // reconnecting across an upgrade must not produce a new strategy trigger.
                let prefix = if binding.channel == ChannelKind::IndividualTrade { "individual-trade" } else { "trade" };
                let event = self.make_event(
                    &binding,
                    payload,
                    format!("{prefix}:{native_id}"),
                    occurred_ns,
                    Continuity::complete(),
                );
                Ok(vec![Sequenced::Event(event)])
            }
            WireMessage::MarkPrice {
                mark,
                index,
                funding,
                next_funding_ns,
                occurred_ns,
            } => {
                let mut events = Vec::new();
                let identity_time = occurred_ns.ok_or(EconError::NotFound { what: "mark update event time for native identity" })?;
                let mark_binding = self.binding_for(ChannelKind::PerpMark)?.clone();
                events.push(Sequenced::Event(self.make_event(
                    &mark_binding,
                    MarketPayload::PerpMark { price: mark },
                    format!("mark:{identity_time}"),
                    occurred_ns,
                    Continuity::complete(),
                )));
                if let Some(index) = index {
                    let index_binding = self.binding_for(ChannelKind::PerpIndex)?.clone();
                    events.push(Sequenced::Event(self.make_event(
                        &index_binding,
                        MarketPayload::PerpIndex { price: index },
                        format!("index:{identity_time}"),
                        occurred_ns,
                        Continuity::complete(),
                    )));
                }
                if let Some(rate) = funding {
                    let funding_binding = self.binding_for(ChannelKind::PerpFunding)?.clone();
                    events.push(Sequenced::Event(self.make_event(
                        &funding_binding,
                        MarketPayload::PerpFunding {
                            rate,
                            next_funding_ns,
                        },
                        format!("funding:{identity_time}"),
                        occurred_ns,
                        Continuity::complete(),
                    )));
                }
                Ok(events)
            }
            WireMessage::Quote {
                update_id,
                bid,
                bid_qty: _,
                ask,
                ask_qty: _,
                occurred_ns,
            } => {
                let binding = self.binding_for(ChannelKind::Quote)?.clone();
                let event = self.make_event(
                    &binding,
                    MarketPayload::Quote { bid, ask },
                    format!("quote:{update_id}"),
                    occurred_ns,
                    Continuity::complete(),
                );
                Ok(vec![Sequenced::Event(event)])
            }
        }
    }

    pub(crate) fn restart_book_stream(&mut self) -> bool {
        let WireSource::PublicWs { session, pending, reconnects, max_reconnects, .. } = &mut self.source else {
            return false;
        };
        if *reconnects > *max_reconnects {
            return false;
        }
        *session = None;
        pending.clear();
        self.pending.clear();
        true
    }

    pub fn archive_wire(&mut self, archive:&RawArchive) {
        self.raw_sink=Some(archive.input());
    }

    fn observe_wire(&mut self, frame: &str, rest: bool) -> Result<()> {
        let observed=match &self.source {
            WireSource::PublicWs{last_received,..} if !rest=>Some(*last_received),
            other if other.is_public()=>Some(wall_ns()),
            _=>None,
        };
        self.received=observed;
        if let Some(raw)=&self.raw_sink {
            raw.append(&Json::object().set("schema",Json::str("myrmeon-raw-wire/1"))
                .set("source",Json::str(self.source.transport())).set("generation",Json::int(self.generation as i64))
                .set("protocol",Json::str(self.protocol.as_str())).set("instrument",Json::str(self.bindings[0].instrument.as_str()))
                .set("received_at_ns",observed.map(Json::int).unwrap_or(Json::Null))
                .set("text",Json::str(frame)).set("wire_sha256",Json::str(Digest::of(frame.as_bytes()).hex())))?;
        }
        Ok(())
    }

    fn decode_next(&mut self) -> Result<Option<Vec<Sequenced>>> {
        let Some(frame) = self.source.next_frame()? else {
            return Ok(None);
        };
        self.decode_frame(&frame).map(Some)
    }

    /// Decode one already-read wire frame. This is shared by blocking and idle-aware feed
    /// paths so the typed boundary and sequencing rules are identical.
    fn decode_frame(&mut self, frame: &str) -> Result<Vec<Sequenced>> {
        // A reconnect restarts source sequencing under a new generation.
        let reconnects = self.generation_offset.checked_add(u64::from(self.source.reconnects()))
            .ok_or(EconError::Overflow("Reader source generation"))?;
        if reconnects > self.generation {
            self.generation = reconnects;
            self.bridge.last_update_id = None;
            if self.refresh_recording { self.refresh_invalidated = true; }
        }
        self.observe_wire(frame,false)?;
        let value = match Json::parse(frame) {
            Ok(value) => value,
            Err(error) => {
                return Err(EconError::InvalidJson(format!(
                    "wire frame is not canonical JSON: {error}"
                )))
            }
        };
        let doc=value.get("data").unwrap_or(&value);
        if let Some(sym)=doc.get("s").and_then(Json::as_str) {
            if !sym.eq_ignore_ascii_case(self.bindings[0].instrument.as_str()) {return Err(EconError::InvalidInput("foreign instrument in wire frame".into()));}
        }
        let messages = decode_wire(self.protocol, &value, self.received.unwrap_or(0))?;
        self.decoded_messages += messages.len() as u64;
        let mut sequenced = Vec::new();
        for message in messages {
            sequenced.extend(self.sequence_message(message)?);
        }
        Ok(sequenced)
    }

    /// Idle-aware next event for the Reader refresh scheduler:
    /// `Ok(None)` = no frame within the idle interval; `Ok(Some(None))` = feed closed;
    /// `Ok(Some(Some(event)))` = one typed event.
    pub fn next_event_poll(&mut self, idle: Duration) -> Result<Option<Option<NormalizedMarketEvent>>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(Some(event)));
            }
            match self.source.next_frame_poll(idle)? {
                FrameStep::Idle => return Ok(None),
                FrameStep::Closed => return Ok(Some(None)),
                FrameStep::Frame(frame) => {
                    let sequenced = self.decode_frame(&frame)?;
                    for item in sequenced {
                        match item {
                            Sequenced::Event(event) | Sequenced::Gap(event) => self.pending.push_back(event),
                            Sequenced::Duplicate | Sequenced::Nothing => {}
                        }
                    }
                }
            }
        }
    }
}

impl MarketDataAdapter for BinanceWireAdapter {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }

    fn discover(&self) -> Vec<SourceBinding> {
        self.bindings.clone()
    }

    /// Controlled snapshot path: the last successfully decoded snapshot template is
    /// re-published under the current source generation (a real re-snapshot in this
    /// controlled feed). No values are synthesized when the feed provided none.
    fn snapshot(&mut self, binding: &SourceBinding) -> Result<NormalizedMarketEvent> {
        if binding.channel != ChannelKind::BookSnapshot {
            return Err(EconError::Unsupported(
                "controlled snapshot is only defined for the book snapshot channel",
            ));
        }
        if self.source.is_public_ws() {
            // Real documented bridge source: fetch a *fresh* REST depth snapshot (validated
            // against the real exchange filters) rather than resending a stale template.
            let frame = self.source.public_ws_snapshot_frame()?;
            self.observe_wire(&frame,true)?;
            let value = Json::parse(&frame)?;
            for message in decode_wire(self.protocol, &value, self.received.unwrap_or(0))? {
                if matches!(message, WireMessage::Snapshot { .. }) {
                    for sequenced in self.sequence_message(message)? {
                        if let Sequenced::Event(event) = sequenced {
                            return Ok(event);
                        }
                    }
                }
            }
            return Err(EconError::InvalidInput(
                "public REST depth snapshot did not decode to a book snapshot".into(),
            ));
        }
        // Declared full depth is either provided or explicitly reported unsupported; the
        // adapter never silently serves a shallower ladder than the binding declares.
        if binding.required_depth > self.capability.max_depth {
            return Err(EconError::Unsupported(
                "declared required depth exceeds the provided published depth",
            ));
        }
        let Some(template) = self.snapshot_template.clone() else {
            return Err(EconError::Unsupported(
                "controlled feed has not provided a book snapshot yet",
            ));
        };
        if let WireMessage::Snapshot {
            update_id,
            bids,
            asks,
            occurred_ns,
        } = template
        {
            self.bridge.last_update_id = Some(update_id);
            let binding = self.binding_for(ChannelKind::BookSnapshot)?.clone();
            Ok(self.make_event(
                &binding,
                MarketPayload::Book {
                    image: None,
                    is_snapshot: true,
                    bids,
                    asks,
                    update_id: Some(update_id),
                },
                format!("snapshot-resend:{update_id}"),
                occurred_ns,
                Continuity::complete(),
            ))
        } else {
            Err(EconError::Unsupported(
                "controlled snapshot template is not a book snapshot",
            ))
        }
    }

    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(event));
            }
            let Some(sequenced) = self.decode_next()? else {
                return Ok(None);
            };
            for item in sequenced {
                match item {
                    Sequenced::Event(event) => self.pending.push_back(event),
                    Sequenced::Gap(event) => self.pending.push_back(event),
                    Sequenced::Duplicate | Sequenced::Nothing => {}
                }
            }
        }
    }
}

/// Historical adapter over the same decoder/typed boundary (Backtest/Replay driver use).
pub struct FixtureHistoricalAdapter {
    inner: BinanceWireAdapter,
}

impl FixtureHistoricalAdapter {
    pub fn new(
        protocol: WireProtocol,
        instrument: &str,
        authorized_scope: &str,
        required_depth: u32,
        path: &Path,
    ) -> Result<FixtureHistoricalAdapter> {
        Ok(FixtureHistoricalAdapter {
            inner: BinanceWireAdapter::fixture(
                protocol,
                instrument,
                authorized_scope,
                required_depth,
                path,
            )?,
        })
    }
}

impl HistoricalMarketAdapter for FixtureHistoricalAdapter {
    fn capability(&self) -> &AdapterCapability {
        self.inner.capability()
    }

    fn bindings(&self) -> Vec<SourceBinding> {
        self.inner.discover()
    }

    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        self.inner.next_event()
    }
}

/// Exact sequence range of Raw records that were never written (a real gap, never fabricated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRange {
    pub first_seq: u64,
    pub last_seq: u64,
    pub count: u64,
}

impl RawRange {
    fn new(first_seq: u64, last_seq: u64, count: u64) -> RawRange {
        RawRange {
            first_seq,
            last_seq,
            count,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("first_seq", Json::int(self.first_seq as i64))
            .set("last_seq", Json::int(self.last_seq as i64))
            .set("count", Json::int(self.count as i64))
    }
}

/// One enqueued Raw record. `seq` is assigned at accept time and survives retries; it is
/// also embedded in the written JSON as `raw_seq` so a real file readback can verify order,
/// detect duplicates and locate exact missing ranges instead of trusting an enqueue counter.
#[derive(Debug, Clone)]
struct RawRecord {
    seq: u64,
    line: String,
}

// The FIFO owns the immutable COW pin and the metadata as of takeover. The
// disk writer, never the Reader, materializes and canonicalizes the full ladder.
enum RawQueued {
    Ready(RawRecord, Instant),
    DepthRefresh { seq: u64, record: Json, version: MarketVersion, queued_at: Instant },
}

impl RawQueued {
    fn sequence(&self) -> u64 {
        match self {
            Self::Ready(record, _) => record.seq,
            Self::DepthRefresh { seq, .. } => *seq,
        }
    }

    fn queued_at(&self) -> Instant {
        match self {
            Self::Ready(_, queued_at) | Self::DepthRefresh { queued_at, .. } => *queued_at,
        }
    }

    fn materialize(self) -> RawRecord {
        match self {
            Self::Ready(record, _) => record,
            Self::DepthRefresh { seq, record, version, .. } => {
                let bid_depth = version.certified_depth(0);
                let ask_depth = version.certified_depth(1);
                let all_bids = version.top_book_levels(0, usize::MAX);
                let all_asks = version.top_book_levels(1, usize::MAX);
                let price = |raw: i64| Json::str(Price::from_raw(raw).to_canonical());
                let levels = |rows: &[BookLevel]| Json::array(rows.iter().map(|level| Json::array(vec![
                    price(level.price), Json::str(Qty::from_raw(level.quantity).to_canonical())
                ])).collect());
                let bids = &all_bids[..bid_depth];
                let asks = &all_asks[..ask_depth];
                let bound = |row: Option<&BookLevel>| row.map_or(Json::Null, |level| price(level.price));
                let record = record
                    .set("certified_bid_depth", Json::int(bid_depth as i64))
                    .set("certified_ask_depth", Json::int(ask_depth as i64))
                    .set("bids", levels(bids)).set("asks", levels(asks))
                    .set("coverage", Json::object()
                        .set("certified_bid_depth", Json::int(bid_depth as i64))
                        .set("certified_ask_depth", Json::int(ask_depth as i64))
                        .set("bid_price_min", bound(bids.last())).set("bid_price_max", bound(bids.first()))
                        .set("ask_price_min", bound(asks.first())).set("ask_price_max", bound(asks.last())))
                    .set("takeover_bid_depth", Json::int(bid_depth as i64))
                    .set("takeover_ask_depth", Json::int(ask_depth as i64))
                    .set("ladder_state", Json::object()
                        .set("schema", Json::str("myrmeon-binance-cow-state/1"))
                        .set("seed_bid_bound", version.seed_boundary(0).map_or(Json::Null, price))
                        .set("seed_ask_bound", version.seed_boundary(1).map_or(Json::Null, price))
                        .set("all_bids", levels(&all_bids)).set("all_asks", levels(&all_asks)));
                RawRecord { seq, line: record.canonical_string() }
            }
        }
    }
}

// Bound the unconfirmed prefix, including the writer's staged batch. Charge a
// lazy depth refresh for its shared pages and encoded/staged representation based
// on its full retained level count, without reading each level on the Reader.
const RAW_OUTSTANDING_RECORDS: usize = 8_192;
const RAW_OUTSTANDING_BYTES: usize = 32 * 1024 * 1024;
const RAW_REFRESH_LEVEL_CHARGE: usize = 512;

/// Maximum records staged for the existing file sink write batch.
const RAW_BATCH_RECORDS: usize = 256;

/// Retained recent sink error strings in the report.
const RAW_ERRORS_KEPT: usize = 16;

/// Real Raw sink abstraction. The production sink is a persistent append file handle; tests
/// inject a closure sink (e.g. a paused/slow/failing sink) through the exact same writer
/// thread and drain semantics.
trait RawSink: Send {
    /// Write the leading records of `records`. `Ok(n)` = exactly `n` leading records are
    /// accepted by the sink; `Err((n, error))` = `n` were accepted and the next one failed.
    fn write_batch(
        &mut self,
        records: &mut VecDeque<RawRecord>,
    ) -> std::result::Result<usize, (usize, String)>;
    fn close(&mut self) -> std::result::Result<(), String>;
    fn kind(&self) -> &'static str;
    fn bytes_written(&self) -> u64;
    fn tail_repairs(&self) -> u64 {
        0
    }
}

/// Persistent append-file sink. The handle is opened once and reused; on any write error the
/// handle is closed and the next attempt reopens it after repairing a partial trailing line,
/// so a retried record is never duplicated and a partial write is never counted as written.
struct FileRawSink {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
    tail_repairs: u64,
    retry_offset: Option<u64>,
}

impl FileRawSink {
    fn new(path: PathBuf) -> FileRawSink {
        FileRawSink {
            path,
            file: None,
            bytes: 0,
            tail_repairs: 0,
            retry_offset: None,
        }
    }

    fn open(&mut self) -> std::io::Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let compressed = self.path.extension().is_some_and(|ext| ext == "zst");
        let mut file = OpenOptions::new()
            .create_new(compressed && self.retry_offset.is_none())
            .create(!compressed)
            .read(true)
            .write(true)
            .open(&self.path)?;
        if let Some(offset) = self.retry_offset {
            // Only this writer owns the append file. Rewind the entire failed batch,
            // including any complete lines, before re-emitting it.
            file.set_len(offset)?;
            self.retry_offset = None;
        }
        let repaired = if compressed { 0 } else { repair_raw_tail(&mut file)? };
        self.tail_repairs += repaired;
        self.file = Some(file);
        Ok(())
    }
}

impl RawSink for FileRawSink {
    fn write_batch(
        &mut self,
        records: &mut VecDeque<RawRecord>,
    ) -> std::result::Result<usize, (usize, String)> {
        if let Err(error) = self.open() {
            return Err((
                0,
                format!(
                    "raw archive open {}: {error}",
                    self.path.display()
                ),
            ));
        }
        let mut buffer = String::new();
        let batch = records.len().min(RAW_BATCH_RECORDS);
        for record in records.iter().take(batch) {
            buffer.push_str(&record.line);
            buffer.push('\n');
        }
        let file = self.file.as_mut().expect("opened above");
        let start = file.seek(SeekFrom::End(0)).map_err(|e|(0,e.to_string()))?;
        let compressed;
        let bytes = if self.path.extension().is_some_and(|ext| ext == "zst") {
            let mut encoder = zstd::Encoder::new(Vec::new(), 3).map_err(|e| (0, e.to_string()))?;
            encoder.include_checksum(true).map_err(|e| (0, e.to_string()))?;
            encoder.write_all(buffer.as_bytes()).map_err(|e| (0, e.to_string()))?;
            compressed = encoder.finish().map_err(|e| (0, e.to_string()))?;
            compressed.as_slice()
        } else {
            buffer.as_bytes()
        };
        let write = file.write_all(bytes)
            .and_then(|_| file.flush());
        match write {
            Ok(()) => {
                self.bytes = self.bytes.saturating_add(bytes.len() as u64);
                Ok(batch)
            }
            Err(error) => {
                // A partial write may have reached the file. Drop the handle; the reopen
                // path repairs the trailing partial line before anything is retried.
                self.retry_offset = Some(start);
                self.file = None;
                Err((0, format!("raw archive write: {error}")))
            }
        }
    }

    fn close(&mut self) -> std::result::Result<(), String> {
        // An empty, successfully completed acquisition still has a verifiable
        // empty on-disk prefix. A failed final reopen remains explicitly failed.
        self.open().map_err(|err|format!("raw archive final open: {err}"))?;
        if let Some(mut file) = self.file.take() {
            if self.bytes == 0 && self.path.extension().is_some_and(|ext| ext == "zst") {
                let empty = zstd::encode_all(std::io::empty(), 3).map_err(|e| e.to_string())?;
                file.write_all(&empty).map_err(|e| e.to_string())?;
                self.bytes = empty.len() as u64;
            }
            file.flush()
                .and_then(|_| file.sync_all())
                .map_err(|error| format!("raw archive close: {error}"))?;
        }
        Ok(())
    }

    fn kind(&self) -> &'static str {
        "file"
    }

    fn bytes_written(&self) -> u64 {
        self.bytes
    }

    fn tail_repairs(&self) -> u64 {
        self.tail_repairs
    }
}

/// Test/evidence sink: any closure that observes the sink contract. Blocking here pauses the
/// real writer thread (a true sink pause), returning an error injects a real sink failure.
struct ClosureRawSink<F>
where
    F: FnMut(&str) -> std::io::Result<()> + Send,
{
    writer: F,
}

impl<F> RawSink for ClosureRawSink<F>
where
    F: FnMut(&str) -> std::io::Result<()> + Send,
{
    fn write_batch(
        &mut self,
        records: &mut VecDeque<RawRecord>,
    ) -> std::result::Result<usize, (usize, String)> {
        let mut written = 0usize;
        for record in records.iter() {
            match (self.writer)(&record.line) {
                Ok(()) => written += 1,
                Err(error) => {
                    return Err((written, format!("raw archive sink: {error}")));
                }
            }
        }
        Ok(written)
    }

    fn close(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn kind(&self) -> &'static str {
        "closure"
    }

    fn bytes_written(&self) -> u64 {
        0
    }
}

/// Return `true` when the file's last byte is a newline (or the file is empty).
fn file_ends_with_newline(file: &mut File) -> std::io::Result<bool> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::Start(len - 1))?;
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte)?;
    Ok(byte[0] == b'\n')
}

/// Truncate a file to the end of its last newline (removing a partial trailing line, or the
/// whole file when it contains no newline). Returns whether anything was truncated.
fn truncate_to_last_newline(file: &mut File) -> std::io::Result<bool> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut pos = len;
    let mut chunk = vec![0u8; 65_536];
    loop {
        let start = pos.saturating_sub(chunk.len() as u64);
        file.seek(SeekFrom::Start(start))?;
        let take = (pos - start) as usize;
        file.read_exact(&mut chunk[..take])?;
        if let Some(index) = chunk[..take].iter().rposition(|byte| *byte == b'\n') {
            let good = start + index as u64 + 1;
            if good < len {
                file.set_len(good)?;
                return Ok(true);
            }
            return Ok(false);
        }
        if start == 0 {
            file.set_len(0)?;
            return Ok(true);
        }
        pos = start;
    }
}

/// Truncate the last complete line (used when the final newline-terminated line is not valid
/// JSON, i.e. content corruption rather than a partial tail).
fn truncate_last_line(file: &mut File) -> std::io::Result<bool> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut pos = len - 1;
    let mut chunk = vec![0u8; 65_536];
    loop {
        let start = pos.saturating_sub(chunk.len() as u64);
        file.seek(SeekFrom::Start(start))?;
        let take = (pos - start) as usize;
        file.read_exact(&mut chunk[..take])?;
        if let Some(index) = chunk[..take].iter().rposition(|byte| *byte == b'\n') {
            let good = start + index as u64 + 1;
            file.set_len(good)?;
            return Ok(true);
        }
        if start == 0 {
            file.set_len(0)?;
            return Ok(true);
        }
        pos = start;
    }
}

/// Read the last newline-terminated line of the file (bounded scan, integrity check only).
fn read_last_complete_line(file: &mut File) -> std::io::Result<Option<String>> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(None);
    }
    let end = len-1;
    let mut offset = end;
    let mut buf=[0_u8;8192];
    let start = loop {
        let from=offset.saturating_sub(buf.len() as u64);
        let size=(offset-from) as usize;
        file.seek(SeekFrom::Start(from))?;
        file.read_exact(&mut buf[..size])?;
        if let Some(i)=buf[..size].iter().rposition(|c|*c==b'\n') {break from+i as u64+1;}
        if from==0 {break 0;}
        offset=from;
    };
    file.seek(SeekFrom::Start(start))?;
    let mut line=String::new();
    file.take(end-start).read_to_string(&mut line)?;
    Ok(Some(line))
}

/// Repair a pre-existing partial/corrupt tail before appending: a crash can leave a partial
/// line (no trailing newline) or a fully flushed but unparseable line. Both are truncated to
/// the last complete valid JSON line, so a retried record can never duplicate a partial copy.
fn repair_raw_tail(file: &mut File) -> std::io::Result<u64> {
    let mut repaired = 0u64;
    if !file_ends_with_newline(file)? {
        if truncate_to_last_newline(file)? {
            repaired += 1;
        }
    }
    loop {
        let Some(last) = read_last_complete_line(file)? else {
            break;
        };
        if Json::parse(&last).is_ok() {
            break;
        }
        if truncate_last_line(file)? {
            repaired += 1;
        } else {
            break;
        }
    }
    Ok(repaired)
}

/// Verified readback of the actual Raw file for the archive session. This is what the
/// completeness claim is based on; counters alone are never treated as proof.
#[derive(Debug, Clone, Default)]
pub struct RawReadback {
    /// Count only normalized market rows seen in this session on disk. Wire,
    /// reconnect and ladder maintenance records are separate evidence.
    pub market_channels: BTreeMap<String, u64>,
    pub qualifying_events: u64,
    pub content_sha256: String,
    pub out_of_order: u64,
    pub read_error: Option<String>,
    pub records: u64,
    pub unique_records: u64,
    pub duplicates: u64,
    pub malformed: u64,
    pub other_session_records: u64,
    pub missing_newline_tail: bool,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
    pub gap_ranges: Vec<RawRange>,
    pub bytes: u64,
}

impl RawReadback {
    fn observe_market(&mut self, row: &Json) {
        let (channel, usable) = match row.get("schema").and_then(Json::as_str) {
            Some("myrmeon-raw-market-row/1") => ("CUT", true),
            Some("myrmeon-raw-market-event/1") => {
                let Some(event) = row.get("event") else { return };
                let Ok(channel) = event.str_field("channel") else { return };
                (channel, event.str_field("continuity") == Ok("COMPLETE"))
            }
            _ => return,
        };
        *self.market_channels.entry(channel.to_owned()).or_default() += 1;
        self.qualifying_events += u64::from(usable);
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-raw-readback/1"))
            .set("market_channels", Json::Object(self.market_channels.iter()
                .map(|(k, v)| (k.clone(), Json::int(*v as i64))).collect()))
            .set("qualifying_events", Json::int(self.qualifying_events as i64))
            .set("content_sha256",Json::str(&self.content_sha256))
            .set("out_of_order",Json::int(self.out_of_order as i64))
            .set("read_error", self.read_error.as_ref().map(Json::str).unwrap_or(Json::Null))
            .set("records", Json::int(self.records as i64))
            .set("unique_records", Json::int(self.unique_records as i64))
            .set("duplicates", Json::int(self.duplicates as i64))
            .set("malformed", Json::int(self.malformed as i64))
            .set(
                "other_session_records",
                Json::int(self.other_session_records as i64),
            )
            .set(
                "missing_newline_tail",
                Json::Bool(self.missing_newline_tail),
            )
            .set(
                "first_seq",
                match self.first_seq {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "last_seq",
                match self.last_seq {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "gap_ranges",
                Json::array(
                    self.gap_ranges
                        .iter()
                        .map(RawRange::to_json)
                        .collect(),
                ),
            )
            .set("bytes", Json::int(self.bytes as i64))
    }
}

/// Final report of one Raw archive session: enqueued/accepted/written are distinct, only
/// confirmed writes count as written, and completeness is only claimed with a readback.
#[derive(Debug, Clone, Default)]
pub struct RawArchiveReport {
    pub content_sha256: String,
    pub close_error: Option<String>,
    pub session: String,
    pub sink: String,
    pub configured_capacity: usize,
    pub offered: u64,
    pub rejected_range: Option<RawRange>,
    pub first_rejection_reason: Option<&'static str>,
    pub outstanding_charged_bytes_peak: usize,
    pub enqueued: u64,
    pub written: u64,
    pub failed: u64,
    pub residual: u64,
    pub outstanding_records_peak: u64,
    pub staged_records_peak: usize,
    pub staged_jsonl_bytes_peak: u64,
    pub max_wait_to_stage_ns: u64,
    pub write_errors: u64,
    pub retries: u64,
    pub bytes_written: u64,
    pub tail_repairs: u64,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
    pub last_written_seq: Option<u64>,
    pub failures: Vec<RawRange>,
    pub residual_range: Option<RawRange>,
    pub errors: Vec<String>,
    pub readback: Option<RawReadback>,
    pub integrity: String,
}

impl RawArchiveReport {
    /// `COMPLETE` requires a real readback that proves every accepted record is present
    /// exactly once; without a readback the copy is explicitly `UNVERIFIED`, never complete.
    pub fn complete(&self) -> bool {
        self.integrity == "COMPLETE"
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-raw-archive-report/1"))
            .set("content_sha256",Json::str(&self.content_sha256))
            .set("close_error",self.close_error.as_ref().map(Json::str).unwrap_or(Json::Null))
            .set("session", Json::str(self.session.clone()))
            .set("sink", Json::str(self.sink.clone()))
            .set(
                "configured_queue_capacity",
                Json::int(self.configured_capacity as i64),
            )
            .set("fifo", Json::str("bounded"))
            .set("outstanding_record_capacity", Json::int(RAW_OUTSTANDING_RECORDS as i64))
            .set("outstanding_charged_byte_capacity", Json::int(RAW_OUTSTANDING_BYTES as i64))
            .set("outstanding_charged_bytes_peak", Json::int(self.outstanding_charged_bytes_peak as i64))
            .set("offered", Json::int(self.offered as i64))
            .set("rejected_range", self.rejected_range.as_ref().map_or(Json::Null, RawRange::to_json))
            .set("first_rejection_reason", self.first_rejection_reason.map_or(Json::Null, Json::str))
            .set("enqueued", Json::int(self.enqueued as i64))
            .set("written", Json::int(self.written as i64))
            .set("failed", Json::int(self.failed as i64))
            .set("residual", Json::int(self.residual as i64))
            .set("outstanding_records_peak", Json::int(self.outstanding_records_peak as i64))
            .set("staged_records_peak", Json::int(self.staged_records_peak as i64))
            .set("staged_jsonl_bytes_peak", Json::int(self.staged_jsonl_bytes_peak as i64))
            .set("max_wait_to_stage_ns", Json::int(self.max_wait_to_stage_ns as i64))
            .set("write_errors", Json::int(self.write_errors as i64))
            .set("retries", Json::int(self.retries as i64))
            .set("bytes_written", Json::int(self.bytes_written as i64))
            .set("tail_repairs", Json::int(self.tail_repairs as i64))
            .set(
                "first_seq",
                match self.first_seq {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "last_seq",
                match self.last_seq {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "last_written_seq",
                match self.last_written_seq {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "unwritten_ranges",
                Json::array(self.failures.iter().map(RawRange::to_json).collect()),
            )
            .set(
                "residual_range",
                match &self.residual_range {
                    Some(range) => range.to_json(),
                    None => Json::Null,
                },
            )
            .set(
                "errors",
                Json::array(
                    self.errors
                        .iter()
                        .map(|error| Json::str(error.clone()))
                        .collect(),
                ),
            )
            .set(
                "readback",
                match &self.readback {
                    Some(readback) => readback.to_json(),
                    None => Json::Null,
                },
            )
            .set("integrity", Json::str(self.integrity.clone()))
            .set("complete", Json::Bool(self.complete()))
    }
}

#[derive(Debug, Default)]
struct RawWriterReport {
    pub content_sha256: String,
    pub close_error: Option<String>,
    written: u64,
    failed: u64,
    residual: u64,
    staged_records_peak: usize,
    staged_jsonl_bytes_peak: u64,
    max_wait_to_stage_ns: u64,
    write_errors: u64,
    retries: u64,
    last_written_seq: Option<u64>,
    failures: Vec<RawRange>,
    residual_range: Option<RawRange>,
    errors: Vec<String>,
    bytes_written: u64,
    tail_repairs: u64,
    sink: String,
}

fn push_bounded_error(errors: &mut Vec<String>, error: String) {
    errors.push(error);
    if errors.len() > RAW_ERRORS_KEPT {
        errors.remove(0);
    }
}

fn range_of(pending: &VecDeque<RawRecord>) -> Option<RawRange> {
    let first = pending.front()?.seq;
    let last = pending.back()?.seq;
    Some(RawRange::new(first, last, pending.len() as u64))
}

/// Background writer loop for every sink kind. It drains the accepted FIFO and retries
/// actual sink failures. Final unwritten records retain their exact sequence range.
fn run_raw_writer(
    sink: &mut dyn RawSink,
    rx: &Receiver<RawQueued>,
    live: &RawLive,
    stop: &AtomicBool,
) -> RawWriterReport {
    let mut report = RawWriterReport::default();
    let mut pending: VecDeque<RawRecord> = VecDeque::new();
    let mut input_closed = false;
    let mut hash=myrmeon_core::sha256::Sha256::new();
    let mut commit = |report: &mut RawWriterReport, pending: &mut VecDeque<RawRecord>, count: usize| {
        for _ in 0..count {
            if let Some(record) = pending.pop_front() {
                hash.update(record.line.as_bytes());
                hash.update(b"\n");
                report.written += 1;
                report.last_written_seq = Some(record.seq);
            }
        }
        live.written.store(report.written, Ordering::Release);
    };
    loop {
        if pending.is_empty() {
            if input_closed {
                break;
            }
            let received = rx.recv_timeout(Duration::from_millis(10)).or_else(|error| {
                if error == RecvTimeoutError::Timeout && stop.load(Ordering::Acquire) {
                    // The last accepted send may race the timeout, but input is now
                    // closed under the enqueue lock, so an empty queue is final.
                    rx.try_recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    Err(error)
                }
            });
            match received {
                Ok(record) => {
                    stage_raw_record(record, &mut pending, &mut report);
                    while pending.len() < RAW_BATCH_RECORDS {
                        match rx.try_recv() {
                            Ok(record) => stage_raw_record(record, &mut pending, &mut report),
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                input_closed = true;
                                break;
                            }
                        }
                    }
                    report.staged_records_peak = report.staged_records_peak.max(pending.len());
                    let staged_bytes = pending.iter().map(|row| row.line.len() as u64 + 1).sum();
                    report.staged_jsonl_bytes_peak = report.staged_jsonl_bytes_peak.max(staged_bytes);
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        }
        match sink.write_batch(&mut pending) {
            Ok(count) => {
                commit(&mut report, &mut pending, count);
                live.committed_bytes.store(sink.bytes_written(), Ordering::Release);
                if count == 0 {
                    // Defensive: a sink must make progress or report an error.
                    report.write_errors += 1;
                    push_bounded_error(&mut report.errors, "raw archive sink made no progress".into());
                    live.write_errors.fetch_add(1, Ordering::Relaxed);
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Err((count, error)) => {
                commit(&mut report, &mut pending, count);
                report.write_errors += 1;
                live.write_errors.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut last) = live.last_error.lock() {
                    *last = Some(error.clone());
                }
                push_bounded_error(&mut report.errors, error);
                if stop.load(Ordering::Acquire) {
                    // Graceful stop: one final attempt; if the sink is still failing the
                    // remaining records are an explicit residual range, never claimed written.
                    match sink.write_batch(&mut pending) {
                        Ok(count) => {
                            commit(&mut report, &mut pending, count);
                            live.committed_bytes.store(sink.bytes_written(), Ordering::Release);
                        }
                        Err((count, error)) => {
                            commit(&mut report, &mut pending, count);
                            report.write_errors += 1;
                            live.write_errors.fetch_add(1, Ordering::Relaxed);
                            push_bounded_error(&mut report.errors, error);
                            break;
                        }
                    }
                } else {
                    report.retries += 1;
                    thread::sleep(Duration::from_millis(2));
                }
            }
        }
        if input_closed && pending.is_empty() {
            break;
        }
    }
    report.residual_range = range_of(&pending);
    // Once the sink has failed its final attempt, only sequence identities are needed.
    // Do not serialize pinned books or materialize the remaining queue into a second backlog.
    if !input_closed {
        for record in rx.try_iter() {
            let seq = record.sequence();
            let range = report.residual_range.get_or_insert_with(|| RawRange::new(seq, seq, 0));
            range.last_seq = seq;
            range.count += 1;
        }
    }
    report.residual = report.residual_range.as_ref().map_or(0, |range| range.count);
    live.failed.store(report.failed, Ordering::Relaxed);
    report.content_sha256=hex(&hash.finalize());
    if let Err(err)=sink.close() {
        report.close_error=Some(err.clone());
        report.write_errors+=1;
        push_bounded_error(&mut report.errors,err);
    }
    report.bytes_written = sink.bytes_written();
    report.tail_repairs = sink.tail_repairs();
    report.sink = sink.kind().to_string();
    report
}

fn stage_raw_record(
    record: RawQueued,
    pending: &mut VecDeque<RawRecord>,
    report: &mut RawWriterReport,
) {
    let wait_ns = record.queued_at().elapsed().as_nanos().min(u64::MAX as u128) as u64;
    report.max_wait_to_stage_ns = report.max_wait_to_stage_ns.max(wait_ns);
    pending.push_back(record.materialize());
}

#[derive(Debug, Default)]
struct RawEnqueue {
    pending: VecDeque<(u64, usize)>,
    bytes: usize,
    bytes_peak: usize,
    offered: u64,
    first_rejection: Option<(u64, &'static str)>,
    closed: bool,
}

impl RawEnqueue {
    fn reject(&mut self, reason: &'static str) -> EconError {
        self.first_rejection.get_or_insert((self.offered, reason));
        EconError::InvalidInput(reason.into())
    }
}

#[derive(Debug, Default)]
struct RawLive {
    enqueue: Mutex<RawEnqueue>,
    enqueued: AtomicU64,
    written: AtomicU64,
    committed_bytes: AtomicU64,
    outstanding_records_peak: AtomicU64,
    failed: AtomicU64,
    write_errors: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl RawLive {
    fn send(&self, tx: &Sender<RawQueued>, prepare: impl FnOnce(u64) -> (RawQueued, usize)) -> Result<u64> {
        let mut queue = self.enqueue.lock().map_err(|_| EconError::Conflict { what: "raw enqueue" })?;
        if queue.closed {
            return Err(EconError::InvalidInput("raw archive is already closed".into()));
        }
        queue.offered += 1;
        if let Some((_, reason)) = queue.first_rejection {
            return Err(EconError::InvalidInput(reason.into()));
        }
        let written = self.written.load(Ordering::Acquire);
        while queue.pending.front().is_some_and(|(seq, _)| *seq <= written) {
            let (_, bytes) = queue.pending.pop_front().expect("confirmed front");
            queue.bytes -= bytes;
        }
        if queue.pending.len() >= RAW_OUTSTANDING_RECORDS {
            return Err(queue.reject("RAW_OUTSTANDING_RECORD_CAPACITY"));
        }
        let seq = queue.offered;
        let (record, charge) = prepare(seq);
        let total = queue.bytes.saturating_add(charge);
        if total > RAW_OUTSTANDING_BYTES {
            return Err(queue.reject("RAW_OUTSTANDING_BYTE_CAPACITY"));
        }
        if tx.send(record).is_err() {
            return Err(queue.reject("RAW_WRITER_STOPPED"));
        }
        queue.pending.push_back((seq, charge));
        queue.bytes = total;
        queue.bytes_peak = queue.bytes_peak.max(total);
        self.outstanding_records_peak.fetch_max(queue.pending.len() as u64, Ordering::Relaxed);
        self.enqueued.store(seq, Ordering::Release);
        Ok(seq)
    }

    fn close_input(&self, stop: &AtomicBool) {
        let mut queue = self.enqueue.lock().unwrap_or_else(|error| error.into_inner());
        queue.closed = true;
        stop.store(true, Ordering::Release);
    }
}

/// Independent, fidelity-preserving Raw archive. A dedicated thread owns the sink and
/// drains the accepted prefix. Producers never wait for disk. After a capacity breach the
/// session records the exact rejected suffix and finishes with an explicit gap. The next
/// independent archive session can resume capture.
pub struct RawArchive {
    tx: Option<Sender<RawQueued>>,
    handle: Option<thread::JoinHandle<RawWriterReport>>,
    live: Arc<RawLive>,
    stop: Arc<AtomicBool>,
    path: Option<PathBuf>,
    session: String,
    configured_capacity: usize,
}

pub(crate) struct RawReadBoundary {
    pub(crate) session: String,
    live: Arc<RawLive>,
}

impl RawReadBoundary {
    pub(crate) fn bytes(&self) -> u64 {
        self.live.committed_bytes.load(Ordering::Acquire)
    }
}

pub(crate) struct RawInput {
    tx:Sender<RawQueued>,
    live:Arc<RawLive>,
    session:String,
}
impl RawInput {
    pub(crate) fn append(&self,value:&Json)->Result<u64> {Self::send(&self.tx,&self.live,&self.session,value)}
    fn send(tx:&Sender<RawQueued>, live:&RawLive, session:&str, value:&Json)->Result<u64> {
        live.send(tx, |seq| {
            let line = value.clone()
                .set("raw_seq", Json::int(seq as i64))
                .set("raw_session", Json::str(session))
                .canonical_string();
            let charge = line.capacity().saturating_add(std::mem::size_of::<RawQueued>());
            (RawQueued::Ready(RawRecord { seq, line }, Instant::now()), charge)
        })
    }
}

/// Generate a session identity for the Raw copy (readback scope, never a security token).
pub(crate) fn open_market_archive(path: &Path) -> std::io::Result<Box<dyn Read>> {
    let file = File::open(path)?;
    if path.extension().is_some_and(|ext| ext == "zst") {
        if file.metadata()?.len() == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "empty Zstd archive"));
        }
        Ok(Box::new(zstd::Decoder::new(file)?))
    } else {
        Ok(Box::new(file))
    }
}

pub(crate) fn new_raw_session() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let digest = sha256(format!("raw-{}-{nanos}", std::process::id()).as_bytes());
    hex(&digest)[..16.min(hex(&digest).len())].to_string()
}

impl RawArchive {
    pub(crate) fn read_boundary(&self) -> RawReadBoundary {
        RawReadBoundary { session: self.session.clone(), live: self.live.clone() }
    }

    pub(crate) fn input(&self) -> RawInput {
        RawInput { tx: self.tx.as_ref().expect("open archive").clone(), live:self.live.clone(), session:self.session.clone() }
    }

    /// Spawn the background writer over an append JSONL file. `configured_capacity` is
    /// retained for report compatibility. The effective outstanding limits are reported separately.
    pub fn spawn(path: PathBuf, configured_capacity: usize) -> Result<RawArchive> {
        let sink: Box<dyn RawSink> = Box::new(FileRawSink::new(path.clone()));
        RawArchive::spawn_inner(sink, Some(path), configured_capacity)
    }

    /// Spawn over any sink closure. Tests/evidence use this to pause, slow or fail the actual
    /// sink through the same writer thread/drain semantics the file path uses.
    pub fn spawn_with_sink<F>(writer: F) -> Result<RawArchive>
    where
        F: FnMut(&str) -> std::io::Result<()> + Send + 'static,
    {
        RawArchive::spawn_inner(Box::new(ClosureRawSink { writer }), None, 0)
    }

    fn spawn_inner(
        sink: Box<dyn RawSink>,
        path: Option<PathBuf>,
        configured_capacity: usize,
    ) -> Result<RawArchive> {
        let (tx, rx) = channel::<RawQueued>();
        let live = Arc::new(RawLive::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_live = live.clone();
        let thread_stop = stop.clone();
        let session = new_raw_session();
        let handle = thread::spawn(move || {
            let mut sink = sink;
            run_raw_writer(&mut *sink, &rx, &thread_live, &thread_stop)
        });
        Ok(RawArchive {
            tx: Some(tx),
            handle: Some(handle),
            live,
            stop,
            path,
            session,
            configured_capacity,
        })
    }

    /// Accept one Raw record within the outstanding limits without waiting for the sink. The
    /// returned sequence is the archival order identity embedded in the written record.
    pub fn append(&self, value: &Json) -> Result<u64> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(EconError::InvalidInput(
                "raw archive is already closed".into(),
            ));
        };
        RawInput::send(tx,&self.live,&self.session,value)
    }

    pub(crate) fn append_depth_refresh(&self, value: Json, version: MarketVersion) -> Result<u64> {
        let tx = self.tx.as_ref().ok_or_else(|| EconError::InvalidInput("raw archive is already closed".into()))?;
        self.live.send(tx, |seq| {
            let record = value.set("raw_seq", Json::int(seq as i64)).set("raw_session", Json::str(&self.session));
            let levels = version.book_level_count(0).saturating_add(version.book_level_count(1));
            let metadata = record.canonical_string().capacity().saturating_mul(8);
            let charge = levels.saturating_mul(RAW_REFRESH_LEVEL_CHARGE).saturating_add(metadata)
                .saturating_add(std::mem::size_of::<RawQueued>());
            (RawQueued::DepthRefresh { seq, record, version, queued_at: Instant::now() }, charge)
        })
    }

    /// Accepted (enqueued) records; not a durability claim.
    pub fn enqueued(&self) -> u64 {
        self.live.enqueued.load(Ordering::Acquire)
    }

    /// Confirmed sink writes so far; never inferred from an accepted enqueue.
    pub fn written(&self) -> u64 {
        self.live.written.load(Ordering::Acquire)
    }

    /// Records permanently dropped on an exhausted real-failure backlog (a real gap).
    pub fn failed(&self) -> u64 {
        self.live.failed.load(Ordering::Acquire)
    }

    pub fn write_errors(&self) -> u64 {
        self.live.write_errors.load(Ordering::Acquire)
    }

    pub fn last_error(&self) -> Option<String> {
        self.live
            .last_error
            .lock()
            .ok()
            .and_then(|last| last.clone())
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Drain, close and verify: returns the honest archive report including a file readback.
    pub fn finish(mut self) -> RawArchiveReport {
        self.live.close_input(&self.stop);
        self.tx.take();
        let writer = match self.handle.take() {
            Some(handle) => handle.join().unwrap_or_default(),
            None => RawWriterReport::default(),
        };
        let queue = self.live.enqueue.lock().unwrap_or_else(|error| error.into_inner());
        let mut report = RawArchiveReport {
            offered: queue.offered,
            rejected_range: queue.first_rejection.map(|(first, _)| RawRange::new(first, queue.offered, queue.offered - first + 1)),
            first_rejection_reason: queue.first_rejection.map(|(_, reason)| reason),
            outstanding_charged_bytes_peak: queue.bytes_peak,
            session: self.session.clone(),
            content_sha256:writer.content_sha256,
            close_error:writer.close_error,
            sink: writer.sink.clone(),
            configured_capacity: self.configured_capacity,
            enqueued: self.live.enqueued.load(Ordering::Acquire),
            written: writer.written,
            failed: writer.failed,
            residual: writer.residual,
            outstanding_records_peak: self.live.outstanding_records_peak.load(Ordering::Relaxed),
            staged_records_peak: writer.staged_records_peak,
            staged_jsonl_bytes_peak: writer.staged_jsonl_bytes_peak,
            max_wait_to_stage_ns: writer.max_wait_to_stage_ns,
            write_errors: writer.write_errors,
            retries: writer.retries,
            bytes_written: writer.bytes_written,
            tail_repairs: writer.tail_repairs,
            first_seq: if self.live.enqueued.load(Ordering::Acquire) == 0 {
                None
            } else {
                Some(1)
            },
            last_seq: if self.live.enqueued.load(Ordering::Acquire) == 0 {
                None
            } else {
                Some(self.live.enqueued.load(Ordering::Acquire))
            },
            last_written_seq: writer.last_written_seq,
            failures: writer.failures,
            residual_range: writer.residual_range,
            errors: writer.errors,
            readback: None,
            integrity: "UNVERIFIED".into(),
        };
        if let Some(path) = self.path.as_ref() {
            let mut readback = read_raw_file(path, &self.session);
            if path.extension().is_some_and(|ext| ext == "zst")
                && !path.metadata().is_ok_and(|meta| meta.len() == report.bytes_written) {
                readback.read_error.get_or_insert_with(|| "compressed size differs from writer receipt".into());
            }
            report.readback = Some(readback);
        }
        report.integrity = raw_integrity(&report);
        report
    }
}

impl Drop for RawArchive {
    fn drop(&mut self) {
        // Best-effort graceful stop: drain the FIFO rather than silently dropping accepted
        // records. `finish` is required to obtain the verified report.
        self.live.close_input(&self.stop);
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Real file readback of the archive session: order, exact missing sequence ranges, duplicate
/// detection and malformed/partial tail detection. Counters are not trusted as proof.
pub fn read_raw_file(path: &Path, session: &str) -> RawReadback {
    let mut readback=RawReadback::default();
    let mut contiguous = 0u64;
    let mut unique=BTreeSet::new();
    let mut hash=myrmeon_core::sha256::Sha256::new();
    let result=(|| -> std::io::Result<()> {
        let mut reader=BufReader::new(open_market_archive(path)?);
        let mut line=String::new();
        let mut prior=0;
        loop {
            line.clear();
            let n=reader.read_line(&mut line)?;
            if n==0 {break;}
            readback.bytes+=n as u64;
            readback.missing_newline_tail=!line.ends_with('\n');
            let Ok(value)=Json::parse(line.trim_end()) else {readback.malformed+=1;continue};
            match value.str_field("raw_session") {
                Ok(id) if id!=session => {readback.other_session_records+=1;continue;}
                Err(_) => {readback.malformed+=1;continue;}
                _=>{}
            }
            hash.update(line.as_bytes());
            let Ok(seq)=value.int_field("raw_seq").and_then(|n| u64::try_from(n).map_err(|_|EconError::InvalidInput("negative raw sequence".into()))) else {readback.malformed+=1;continue;};
            if seq==0 {readback.malformed+=1;continue;}
            readback.observe_market(&value);
            readback.records+=1;
            if seq<=prior {readback.out_of_order+=1;}
            prior=seq;
            if seq == 0 { readback.malformed += 1; continue; }
            if seq == contiguous + 1 {
                contiguous = seq;
                while unique.remove(&(contiguous + 1)) { contiguous += 1; }
            } else if seq > contiguous {
                unique.insert(seq);
            }
        }
        Ok(())
    })();
    readback.read_error=result.err().map(|e|e.to_string());
    readback.content_sha256=hex(&hash.finalize());
    readback.unique_records=contiguous + unique.len() as u64;
    readback.duplicates=readback.records-readback.unique_records;
    readback.first_seq=if contiguous > 0 { Some(1) } else { unique.first().copied() };
    readback.last_seq=unique.last().copied().or((contiguous > 0).then_some(contiguous));
    let mut previous = (contiguous > 0).then_some(contiguous);
    for seq in unique.iter().copied() {
        if let Some(previous) = previous {
            if seq > previous + 1 {
                readback.gap_ranges.push(RawRange::new(
                    previous + 1,
                    seq - 1,
                    seq - previous - 1,
                ));
            }
        }
        previous = Some(seq);
    }
    readback
}

fn raw_integrity(report: &RawArchiveReport) -> String {
    if report.rejected_range.is_some() {
        return "GAPS".into();
    }
    if report.write_errors == u64::MAX {
        return "UNVERIFIED".into();
    }
    match report.readback.as_ref() {
        None => "UNVERIFIED".into(),
        Some(readback) => {
            if report.close_error.is_none() && readback.read_error.is_none()
                && readback.content_sha256==report.content_sha256 && readback.out_of_order==0
                && readback.first_seq==report.first_seq && readback.last_seq==report.last_seq
                && readback.malformed == 0
                && readback.duplicates == 0
                && !readback.missing_newline_tail
                && readback.gap_ranges.is_empty()
                && report.failed == 0
                && report.residual == 0
                && report.written == report.enqueued
                && readback.unique_records == report.enqueued
            {
                "COMPLETE".into()
            } else {
                "GAPS".into()
            }
        }
    }
}

/// Deterministic clock used by the controlled feed; wall time is not part of identity.
pub fn wire_logical_time(ticks_ns: i64) -> LogicalTime {
    LogicalTime::new(
        TimelineId::new("wire").expect("static timeline"),
        ticks_ns,
    )
}

/// Encode a raw archive JSONL record for one normalized event (never on the publish path).
pub fn raw_event_record(event: &NormalizedMarketEvent) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-raw-market-event/1"))
        .set("event", event.to_json())
        .set("event_digest", Json::str(event.digest().hex()))
}

/// In-memory controlled loopback feed helper for tests: serves newline JSON frames over
/// TCP, optionally closing the connection once to exercise reconnect/source-generation.
pub fn spawn_loopback_feed(frames: Vec<String>, close_after: Option<usize>) -> Result<(String, thread::JoinHandle<()>)> {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| EconError::InvalidInput(format!("loopback listener: {error}")))?;
    let addr = listener
        .local_addr()
        .map_err(|error| EconError::InvalidInput(format!("loopback addr: {error}")))?
        .to_string();
    let handle = thread::spawn(move || {
        let Ok((socket, _)) = listener.accept() else {
            return;
        };
        let writer = Arc::new(Mutex::new(socket));
        let mut sent = 0usize;
        for frame in &frames {
            let closed = close_after.is_some_and(|limit| sent == limit);
            if closed {
                break;
            }
            let write = writer
                .lock()
                .map(|mut socket| {
                    use std::io::Write;
                    socket
                        .write_all(frame.as_bytes())
                        .and_then(|_| socket.write_all(b"\n"))
                        .and_then(|_| socket.flush())
                })
                .unwrap_or(Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "loopback mutex poisoned",
                )));
            if write.is_err() {
                break;
            }
            sent += 1;
            thread::sleep(Duration::from_millis(1));
        }
        // Controlled reconnect: accept one more connection and replay the remaining
        // frames so the adapter can prove source-generation handling.
        if close_after.is_some() {
            drop(writer);
            if let Ok((socket, _)) = listener.accept() {
                let mut socket = socket;
                for frame in frames.iter().skip(sent) {
                    use std::io::Write;
                    if socket
                        .write_all(frame.as_bytes())
                        .and_then(|_| socket.write_all(b"\n"))
                        .and_then(|_| socket.flush())
                        .is_err()
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    });
    Ok((addr, handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ws_override_individual_trade_is_declared_and_decoded() {
        let url = "wss://stream.binance.com:9443/stream?streams=btcusdt@depth@100ms/btcusdt@trade/btcusdt@aggTrade/btcusdt@bookTicker";
        let mut adapter = BinanceWireAdapter::public_ws(WireProtocol::BinanceSpot,
            "BTCUSDT", "data:public:read", 5, 5000, Some(url), None, 1, None).unwrap();
        assert!(adapter.capability.channels.contains(&ChannelKind::IndividualTrade));
        assert!(adapter.binding_for(ChannelKind::IndividualTrade).is_ok());
        let trade = Json::parse(r#"{"e":"trade","E":1700000000100,"s":"BTCUSDT","t":4560289571,"p":"100.25","q":"0.5","T":1700000000100,"m":false}"#).unwrap();
        let message = decode_wire(WireProtocol::BinanceSpot, &trade, 1700000000100000000).unwrap().remove(0);
        let Sequenced::Event(event) = adapter.sequence_message(message).unwrap().remove(0) else { panic!("expected individual trade") };
        assert_eq!(event.kind, ChannelKind::IndividualTrade);
        assert!(matches!(event.payload, MarketPayload::IndividualTrade { .. }));
        assert_eq!(event.native_occurrence_id, "individual-trade:4560289571");
    }

    #[test]
    fn public_ws_override_agg_only_does_not_claim_individual_trade() {
        let url = "wss://stream.binance.com:9443/stream?streams=btcusdt@depth@100ms/btcusdt@aggTrade/btcusdt@bookTicker";
        // Even an extra declaration cannot add subscriptions to an already explicit URL.
        let adapter = BinanceWireAdapter::public_ws(WireProtocol::BinanceSpot,
            "BTCUSDT", "data:public:read", 5, 5000, Some(url), None, 1, Some("btcusdt@trade".into())).unwrap();
        assert!(!adapter.capability.channels.contains(&ChannelKind::IndividualTrade));
        assert!(adapter.binding_for(ChannelKind::IndividualTrade).is_err());
    }

    #[test]
    fn public_ws_override_encoded_and_raw_trade_urls_are_recognized() {
        for url in [
            "wss://stream.binance.com:9443/stream?streams=btcusdt%40depth%40100ms%2Fbtcusdt%40trade&timeUnit=MILLISECOND",
            "wss://stream.binance.com:9443/ws/btcusdt@trade",
        ] {
            let adapter = BinanceWireAdapter::public_ws(WireProtocol::BinanceSpot,
                "BTCUSDT", "data:public:read", 5, 5000, Some(url), None, 1, None).unwrap();
            assert!(adapter.binding_for(ChannelKind::IndividualTrade).is_ok());
        }
    }

    #[test]
    fn public_ws_override_rejects_wrong_trade_symbol_or_protocol() {
        for (protocol, url) in [
            (WireProtocol::BinanceSpot, "wss://stream.binance.com:9443/stream?streams=ethusdt@trade"),
            (WireProtocol::BinanceUsdMPerp, "wss://fstream.binance.com/stream?streams=btcusdt@trade"),
            (WireProtocol::BinanceSpot, "wss://stream.binance.com:9443/stream?streams=btcusdt@trade&streams=btcusdt@aggTrade"),
        ] {
            assert!(BinanceWireAdapter::public_ws(protocol, "BTCUSDT", "data:public:read",
                5, 5000, Some(url), None, 1, None).is_err());
        }
    }

    #[test]
    fn public_ws_override_fix_preserves_default_subscription_behavior() {
        let default = BinancePublicEndpoints::spot("BTCUSDT").unwrap();
        assert!(!default.streams.iter().any(|name| name.ends_with("@trade")));
        let extra = BinancePublicEndpoints::from_config(WireProtocol::BinanceSpot,
            "BTCUSDT", None, None, Some("btcusdt@trade")).unwrap();
        assert!(extra.ws_url.contains("/btcusdt@trade"));
        let fixture = BinancePublicEndpoints::from_config(WireProtocol::BinanceSpot,
            "BTCUSDT", Some("ws://127.0.0.1:12345"), None, Some("btcusdt@trade")).unwrap();
        assert!(fixture.streams.contains(&"btcusdt@trade".to_string()));
    }

    #[test]
    fn spot_book_retains_known_levels_through_normal_diff_growth() {
        let level = |price| Level { price: Price::from_raw(price), qty: Qty::from_raw(1) };
        let bids = (1..=5000).map(level).collect::<Vec<_>>();
        let asks = (6000..11000).map(level).collect::<Vec<_>>();
        for protocol in [Some("binance-spot"), None] {
            let mut book = CowBook::for_wire_protocol(protocol);
            let initial = book.apply_snapshot(&bids, &asks).unwrap();
            let version = book.apply_delta(&[level(5001)], &[]).unwrap();
            assert_eq!(initial.book_level_count(0), 5000);
            assert_eq!(version.book_level_count(0), 5001);
            assert_eq!(version.book_level_count(1), 5000);
            assert_eq!(version.best_book_level(0).unwrap().price, 5001);
        }
    }
    #[test]
    fn exchange_missing_time_survives_normalization_and_json_as_null() {
        let protocol = WireProtocol::BinanceSpot;
        let raw = Json::parse(r#"{"s":"BTCUSDT","u":1003,"b":"100","B":"2","a":"101","A":"4"}"#).unwrap();
        let receipt = 1700000111222333444;
        let source = WireSource::Fixture { lines: vec![], index: 0 };
        let mut adapter = BinanceWireAdapter::new(protocol, "BTCUSDT", "data:public:binance-spot", 1, source, 0, 1).unwrap();
        adapter.received = Some(receipt);
        for (frame, expected) in [
            (raw.clone(), None),
            (raw.clone().set("E", Json::int(1700000111221)), Some(1_700_000_111_221_000_000)),
        ] {
            let message = decode_wire(protocol, &frame, receipt).unwrap().remove(0);
            let Sequenced::Event(event) = adapter.sequence_message(message).unwrap().remove(0) else { panic!("expected quote") };
            assert_eq!(event.occurred_at_ns, expected);
            assert_eq!(event.received_at_ns, receipt);
            assert!(event.available_at_ns >= receipt);
            let restored = NormalizedMarketEvent::from_json(&event.to_json()).unwrap();
            assert_eq!(restored, event);
            println!("source {:?}, received {}, available {}", expected, receipt, event.available_at_ns);
        }
        assert!(decode_wire(protocol, &raw.set("T", Json::str("invalid")), receipt).is_err());
    }


    fn levels_json() -> &'static str {
        r#"{"lastUpdateId":100,"bids":[["100.00000000","2.00000000"],["99.50000000","1.00000000"]],"asks":[["100.50000000","3.00000000"],["101.00000000","1.50000000"]]}"#
    }

    fn delta_json(first: u64, last: u64, pu: Option<u64>) -> String {
        let pu_field = match pu {
            Some(pu) => format!(",\"pu\":{pu}"),
            None => String::new(),
        };
        format!(
            r#"{{"e":"depthUpdate","E":1700000000200,"s":"BTCUSDT","U":{first},"u":{last}{pu_field},"b":[["100.00000000","0.00000000"],["99.90000000","4.00000000"]],"a":[["100.40000000","2.00000000"]]}}"#
        )
    }

    fn trade_json() -> &'static str {
        r#"{"e":"aggTrade","E":1700000000100,"s":"BTCUSDT","a":42,"p":"100.25000000","q":"0.50000000","T":1700000000100,"m":false}"#
    }

    fn mark_json() -> &'static str {
        r#"{"e":"markPriceUpdate","E":1700000000300,"s":"BTCUSDT","p":"100.30000000","i":"100.20000000","r":"0.00010000","T":1700000100000}"#
    }

    fn lines(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn temp_fixture(name: &str, frames: &[String]) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("mc-adapter-test").join(std::process::id().to_string());
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        std::fs::write(&path, frames.join("\n")).expect("fixture write");
        path
    }

    #[test]
    fn spot_fixture_decodes_typed_events_and_sequences() {
        let frames = lines(&[levels_json(), &delta_json(101, 105, None), trade_json()]);
        let path = temp_fixture("spot.jsonl", &frames);
        let mut adapter = BinanceWireAdapter::fixture(
            WireProtocol::BinanceSpot,
            "BTCUSDT",
            "data:spot:read",
            5,
            &path,
        )
        .unwrap();
        let snapshot = adapter.next_event().unwrap().unwrap();
        assert_eq!(snapshot.kind, ChannelKind::BookSnapshot);
        assert_eq!(snapshot.binding.alias, "spot-book-snapshot");
        assert_eq!(snapshot.binding.product, Product::Spot);
        let delta = adapter.next_event().unwrap().unwrap();
        assert_eq!(delta.kind, ChannelKind::BookDelta);
        assert_eq!(delta.continuity.status, QualityStatus::Complete);
        assert_eq!(delta.source_sequence, 2);
        let trade = adapter.next_event().unwrap().unwrap();
        assert_eq!(trade.kind, ChannelKind::Trade);
        assert_eq!(trade.binding.alias, "spot-trade");
        match trade.payload {
            MarketPayload::AggregateTrade { price, qty, .. } => {
                assert_eq!(price, Price::parse("100.25").unwrap());
                assert_eq!(qty, Qty::parse("0.5").unwrap());
            }
            other => panic!("unexpected payload {other:?}"),
        }
        assert!(adapter.next_event().unwrap().is_none());
        assert_eq!(adapter.bridge().gaps, 0);
    }

    #[test]
    fn perp_fixture_provides_product_specific_channels() {
        let frames = lines(&[levels_json(), &delta_json(100, 105, Some(99)), trade_json(), mark_json()]);
        let path = temp_fixture("perp.jsonl", &frames);
        let mut adapter = BinanceWireAdapter::fixture(
            WireProtocol::BinanceUsdMPerp,
            "BTCUSDT",
            "data:perp:read",
            5,
            &path,
        )
        .unwrap();
        let mut kinds = Vec::new();
        while let Some(event) = adapter.next_event().unwrap() {
            kinds.push(event.kind);
            if event.kind == ChannelKind::PerpFunding {
                match event.payload {
                    MarketPayload::PerpFunding { rate, next_funding_ns } => {
                        assert_eq!(rate, Cash::parse("0.0001").unwrap());
                        assert_eq!(next_funding_ns, Some(1_700_000_100_000_000_000));
                    }
                    other => panic!("unexpected payload {other:?}"),
                }
            }
        }
        assert!(kinds.contains(&ChannelKind::BookSnapshot));
        assert!(kinds.contains(&ChannelKind::BookDelta));
        assert!(kinds.contains(&ChannelKind::Trade));
        assert!(kinds.contains(&ChannelKind::PerpMark));
        assert!(kinds.contains(&ChannelKind::PerpIndex));
        assert!(kinds.contains(&ChannelKind::PerpFunding));
    }

    #[test]
    fn sequence_gap_is_marked_not_fabricated() {
        let frames = lines(&[levels_json(), &delta_json(120, 125, None)]);
        let path = temp_fixture("gap.jsonl", &frames);
        let mut adapter = BinanceWireAdapter::fixture(
            WireProtocol::BinanceSpot,
            "BTCUSDT",
            "data:spot:read",
            5,
            &path,
        )
        .unwrap();
        adapter.next_event().unwrap().unwrap();
        let gap = adapter.next_event().unwrap().unwrap();
        assert_eq!(gap.kind, ChannelKind::BookDelta);
        assert_eq!(gap.continuity.status, QualityStatus::Gap);
        assert_eq!(adapter.bridge().gaps, 1);
    }

    #[test]
    fn unknown_channel_is_rejected() {
        let frames = lines(&[r#"{"e":"kline","E":1,"s":"BTCUSDT"}"#]);
        let path = temp_fixture("unknown.jsonl", &frames);
        let mut adapter = BinanceWireAdapter::fixture(
            WireProtocol::BinanceSpot,
            "BTCUSDT",
            "data:spot:read",
            5,
            &path,
        )
        .unwrap();
        let error = adapter.next_event().unwrap_err();
        assert!(format!("{error:?}").contains("Unsupported") || format!("{error}").contains("unknown"));
    }

    #[test]
    fn loopback_feed_reconnects_and_bumps_generation() {
        check_loopback_generation(1);
        check_loopback_generation((1u64 << 32) + 1);
    }

    fn check_loopback_generation(initial: u64) {
        let frames = lines(&[levels_json(), &delta_json(101, 105, None)]);
        let (addr, handle) = spawn_loopback_feed(frames, Some(1)).unwrap();
        let mut adapter = BinanceWireAdapter::loopback(
            WireProtocol::BinanceSpot,
            "BTCUSDT",
            "data:spot:read",
            5,
            &addr,
            3,
            0,
        )
        .unwrap();
        adapter.set_source_generation(initial);
        let first = adapter.next_event().unwrap().unwrap();
        assert_eq!(first.source_generation, initial);
        assert_eq!(first.kind, ChannelKind::BookSnapshot);
        // The controlled feed closed after the first frame; the second connection replays
        // the remaining delta under a new source generation and must be re-snapshotted.
        let second = adapter.next_event().unwrap().unwrap();
        assert_eq!(second.source_generation, initial + 1);
        assert_eq!(second.continuity.status, QualityStatus::Gap);
        assert_eq!(adapter.reconnects(), 2);
        let _ = handle.join();
    }

    #[test]
    fn cow_book_publishes_pinned_exact_levels() {
        let mut book = CowBook::default();
        let parsed = Json::parse(levels_json()).unwrap();
        let bids = levels_from_wire(parsed.get("bids")).unwrap();
        let asks = levels_from_wire(parsed.get("asks")).unwrap();
        let pinned = book.apply_snapshot(&bids, &asks).unwrap();
        let (cut_bids, cut_asks) = CowBook::cut_levels(&pinned, 2);
        assert_eq!(cut_bids[0].price, Price::parse("100").unwrap());
        assert_eq!(cut_bids[0].qty, Qty::parse("2").unwrap());
        assert_eq!(cut_asks[0].price, Price::parse("100.5").unwrap());
        let parsed_delta = Json::parse(&delta_json(101, 105, None)).unwrap();
        let delta_bids = levels_from_wire(parsed_delta.get("b")).unwrap();
        let delta_asks = levels_from_wire(parsed_delta.get("a")).unwrap();
        let pinned2 = book.apply_delta(&delta_bids, &delta_asks).unwrap();
        let (new_bids, _) = CowBook::cut_levels(&pinned2, 2);
        assert_eq!(new_bids[0].price, Price::parse("99.9").unwrap());
        // Pinned snapshot version keeps the exact pre-delta cut.
        let (old_bids, _) = CowBook::cut_levels(&pinned, 2);
        assert_eq!(old_bids[0].price, Price::parse("100").unwrap());
        assert_eq!(book.version(), 2);
    }

    #[test]
    fn raw_refresh_pinned_materialization_preserves_fifo_and_seed() {
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let output = received.clone();
        let archive = RawArchive::spawn_with_sink(move |line| {
            output.lock().unwrap().push(line.to_owned());
            Ok(())
        }).unwrap();
        let level = |price, qty| Level { price: Price::from_raw(price), qty: Qty::from_raw(qty) };
        let mut book = CowBook::for_wire_protocol(Some("binance-spot"));
        book.apply_snapshot(&[level(100, 5), level(95, 5)], &[level(101, 5)]).unwrap();
        book.apply_delta(&[level(95, 0), level(90, 2)], &[]).unwrap();
        archive.append(&Json::object().set("kind", Json::str("before"))).unwrap();
        archive.append_depth_refresh(Json::object().set("kind", Json::str("takeover")), book.pinned_version()).unwrap();
        book.apply_delta(&[level(97, 3)], &[]).unwrap();
        archive.append(&Json::object().set("kind", Json::str("after"))).unwrap();
        let report = archive.finish();
        assert_eq!((report.enqueued, report.written, report.residual), (3, 3, 0));
        let lines = received.lock().unwrap();
        let rows: Vec<_> = lines.iter().map(|line| Json::parse(line).unwrap()).collect();
        assert_eq!(rows.iter().map(|row| row.int_field("raw_seq").unwrap()).collect::<Vec<_>>(), vec![1, 2, 3]);
        let row = &rows[1];
        assert_eq!(row.int_field("certified_bid_depth").unwrap(), 1);
        let state = row.get("ladder_state").unwrap();
        assert_eq!(state.str_field("seed_bid_bound").unwrap(), Price::from_raw(95).to_canonical());
        let all_bids = state.get("all_bids").unwrap().as_array().unwrap();
        assert_eq!(all_bids.len(), 2);
        assert_eq!(all_bids[1].as_array().unwrap()[0].as_str().unwrap(), Price::from_raw(90).to_canonical());
    }

    #[test]
    fn idle_poll_preserves_transport_error_after_draining() {
        let (tx, frames) = channel();
        tx.send(Err(EconError::InvalidInput("actual transport error".into()))).unwrap();
        drop(tx);
        let mut sockets = MarketSockets { frames, interrupts: vec![], closing: false,
            close_error: None, readers: vec![], routes: vec![] };
        assert!(matches!(sockets.next_received_poll(Duration::from_millis(1)),
            Some(Err(EconError::InvalidInput(detail))) if detail == "actual transport error"));
    }

    #[test]
    fn retained_raw_prefix_survives_failure_over_65536_and_close_is_observable() {
        struct Sink { attempt:u64, count:u64 }
        impl RawSink for Sink {
            fn write_batch(&mut self,r:&mut VecDeque<RawRecord>)->std::result::Result<usize,(usize,String)> {
                self.attempt+=1;
                if self.attempt==1 {return Err((0,"temporarily busy".into()));}
                for record in r.iter() {self.count+=1;assert_eq!(record.seq,self.count);}
                Ok(r.len())
            }
            fn close(&mut self)->std::result::Result<(),String>{Err("flush failure".into())}
            fn kind(&self)->&'static str{"test"}
            fn bytes_written(&self)->u64{0}
        }
        let (tx,rx)=channel();
        for i in 1..=65_540 {tx.send(RawQueued::Ready(RawRecord{seq:i,line:i.to_string()}, Instant::now())).unwrap();}
        drop(tx);
        let mut sink=Sink{attempt:0,count:0};
        let report=run_raw_writer(&mut sink,&rx,&RawLive::default(),&AtomicBool::new(false));
        assert_eq!((report.written,report.failed,report.residual),(65_540,0,0));
        assert_eq!(report.staged_records_peak, RAW_BATCH_RECORDS);
        assert_eq!(report.close_error.as_deref(),Some("flush failure"));
        println!("A1 sink recovered 65540/65540 in order; final close returned flush failure");
    }

    #[test]
    fn raw_readback_detects_content_changes_and_row_order() {
        let path=temp_fixture("raw-content",&[]); let archive=RawArchive::spawn(path.clone(),1).unwrap();
        archive.append(&Json::object().set("value",Json::int(1))).unwrap();
        archive.append(&Json::object().set("value",Json::int(2))).unwrap();
        let mut report=archive.finish();assert!(report.complete());
        let text=std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path,text.replace("\"value\":1","\"value\":9")).unwrap();
        report.readback=Some(read_raw_file(&path,&report.session));assert_eq!(raw_integrity(&report),"GAPS");
        let rows:Vec<_>=text.lines().collect();std::fs::write(&path,format!("{}\n{}\n",rows[1],rows[0])).unwrap();
        let reordered=read_raw_file(&path,&report.session);assert_eq!(reordered.out_of_order,1);
    }

    #[test]
    fn raw_archive_capacity_seals_exact_rejected_suffix_and_reads_back_accepted_prefix() {
        for (record, accepted, reason) in [
            (Json::object(), RAW_OUTSTANDING_RECORDS, "RAW_OUTSTANDING_RECORD_CAPACITY"),
            (Json::object().set("n", Json::str("n".repeat(RAW_OUTSTANDING_BYTES / 4))), 0,
                "RAW_OUTSTANDING_BYTE_CAPACITY"),
        ] {
            let path = temp_fixture("raw-capacity", &[]);
            let writer_path = path.clone();
            let (resume, paused) = std::sync::mpsc::channel();
            let mut paused = Some(paused);
            let mut file = File::options().append(true).open(writer_path).unwrap();
            let sink = ClosureRawSink { writer: move |line: &str| {
                if let Some(paused) = paused.take() {
                    paused.recv_timeout(Duration::from_secs(5)).map_err(std::io::Error::other)?;
                }
                writeln!(file, "{line}")
            }};
            let archive = RawArchive::spawn_inner(Box::new(sink), Some(path.clone()), 1).unwrap();
            let extra_input = archive.input();
            for _ in 0..accepted {
                archive.append(&record).unwrap();
            }
            let mut accepted_until = accepted;
            if accepted == 0 {
                while accepted_until < 4 && archive.append(&record).is_ok() {
                    accepted_until += 1;
                }
                assert!((1..4).contains(&accepted_until));
            } else {
                assert!(archive.append(&record).unwrap_err().to_string().contains(reason));
            }
            assert!(archive.append(&Json::object()).unwrap_err().to_string().contains(reason));
            assert_eq!(archive.written(), 0);
            resume.send(()).unwrap();
            let report = archive.finish();
            let accepted_until = accepted_until as u64;
            assert_eq!(report.written, accepted_until);
            assert_eq!(report.offered, accepted_until + 2);
            assert_eq!(report.rejected_range, Some(RawRange::new(accepted_until + 1, accepted_until + 2, 2)));
            assert_eq!(report.first_rejection_reason, Some(reason));
            let readback = report.readback.unwrap();
            assert_eq!(readback.content_sha256, report.content_sha256);
            assert_eq!(readback.unique_records, accepted_until);
            assert_eq!(readback.duplicates, 0);
            assert!(readback.gap_ranges.is_empty());
            assert_eq!(report.integrity, "GAPS");
            assert!(extra_input.append(&Json::object()).is_err());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn raw_archive_enqueue_never_waits_for_a_paused_sink_under_budget() {
        use std::sync::atomic::AtomicBool;
        // Deliberately paused independent Raw sink: the caller (market publish path) must
        // never wait for it and ordinary backlog is retained, not dropped.
        let paused = Arc::new(AtomicBool::new(true));
        let gate = paused.clone();
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink_received = received.clone();
        let archive = RawArchive::spawn_with_sink(move |line: &str| {
            while gate.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            sink_received.lock().unwrap().push(line.to_string());
            Ok(())
        })
        .unwrap();
        for index in 0..2_000i64 {
            archive
                .append(&Json::object().set("n", Json::int(index)))
                .unwrap();
        }
        assert_eq!(archive.enqueued(), 2_000);
        // The sink is paused, so nothing can have been confirmed written yet.
        assert_eq!(archive.written(), 0);
        assert_eq!(archive.failed(), 0);
        paused.store(false, Ordering::Release);
        let report = archive.finish();
        assert_eq!(report.enqueued, 2_000);
        assert_eq!(report.outstanding_records_peak, 2_000);
        assert!(report.staged_records_peak <= RAW_BATCH_RECORDS);
        assert_eq!(report.written, 2_000);
        assert_eq!(report.failed, 0);
        assert_eq!(report.residual, 0);
        // Session-scoped audit metadata is embedded in every written record.
        let lines = received.lock().unwrap();
        assert_eq!(lines.len(), 2_000);
        let first = Json::parse(&lines[0]).unwrap();
        assert_eq!(first.int_field("raw_seq").unwrap(), 1);
        assert_eq!(first.str_field("raw_session").unwrap(), report.session);
        // No readback is possible for an injected closure sink: the report is honest and
        // never claims completeness without one.
        assert_eq!(report.readback.is_none(), true);
        assert_eq!(report.integrity, "UNVERIFIED");
    }
}

#[cfg(test)]
mod compressed_archive_test {
    use super::*;

    #[test]
    fn checksummed_batches_preserve_bytes_and_detect_truncation() {
        let sample = std::env::var_os("MYRMEON_RAW_TEST_SAMPLE");
        let lines: Vec<String> = match sample {
            Some(source) => BufReader::new(File::open(source).unwrap()).lines()
                .take(512).collect::<std::io::Result<_>>().unwrap(),
            None => (0..512).map(|seq| format!(r#"{{"seq":{seq}}}"#)).collect(),
        };
        let expected = format!("{}\n", lines.join("\n"));
        let path = std::env::temp_dir().join(format!("{}.jsonl.zst", new_raw_session()));
        let mut sink = FileRawSink::new(path.clone());
        let mut rows: VecDeque<_> = lines.into_iter().enumerate()
            .map(|(index,line)| RawRecord { seq: index as u64 + 1, line }).collect();
        while !rows.is_empty() {
            let count = sink.write_batch(&mut rows).unwrap();
            rows.drain(..count);
        }
        sink.close().unwrap();
        let mut actual = Vec::new();
        open_market_archive(&path).unwrap().read_to_end(&mut actual).unwrap();
        assert_eq!(actual, expected.as_bytes());
        let bytes = path.metadata().unwrap().len();
        println!("Raw sample {} bytes, Zstd {} bytes", actual.len(), bytes);
        File::options().write(true).open(&path).unwrap().set_len(bytes-1).unwrap();
        assert!(open_market_archive(&path).unwrap().read_to_end(&mut Vec::new()).is_err());
        std::fs::remove_file(path).unwrap();
    }
}

/// T15 network policy evidence (controlled loopback only; no real exchange traffic).
#[cfg(test)]
mod network_policy_tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn task15_snapshot_cancel_shuts_down_stalled_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (headers_sent, headers) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut socket);
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{").unwrap();
            headers_sent.send(()).unwrap();
            let mut input = [0u8; 1];
            match socket.read(&mut input) {
                Ok(0) => {}
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                result => panic!("aborted HTTP socket did not close: {result:?}"),
            }
        });
        let spec = SnapshotFetchSpec {
            url: format!("http://{address}/depth"),
            timeout_ms: 5000,
            protocol: WireProtocol::BinanceSpot,
            instrument: "BTCUSDT".into(),
            snapshot_depth: 10,
            rules: None,
            generation: 1,
        };
        let agent = spec.new_agent().unwrap();
        let cancel = agent.clone();
        let worker = thread::spawn(move || spec.fetch_with_agent(&agent));
        headers.recv_timeout(Duration::from_secs(3)).unwrap();
        let cancelled_at = Instant::now();
        cancel.shutdown();
        assert!(worker.join().unwrap().is_err(), "unfinished body cannot become a snapshot");
        let elapsed = cancelled_at.elapsed();
        assert!(elapsed < Duration::from_secs(1), "slow socket cancellation took {elapsed:?}");
        server.join().unwrap();
        eprintln!("T15 snapshot cancellation closed the socket in {} ms (5000 ms configured timeout)", elapsed.as_millis());
    }

    #[test]
    fn ws_reconnect_delay_is_bounded_exponential_with_reproducible_jitter() {
        let base = 500u64;
        for attempt in 1..=8u32 {
            let delay = ws_reconnect_delay(attempt, base);
            let exponential = base.saturating_mul(1u64 << (attempt - 1).min(16)).min(WS_RECONNECT_MAX_MS);
            assert!(u64::try_from(delay.as_millis()).unwrap() >= exponential, "attempt {attempt}: {delay:?}");
            assert!(
                u64::try_from(delay.as_millis()).unwrap() <= exponential + (exponential / 4).max(1),
                "attempt {attempt}: {delay:?}"
            );
            // Reproducible: same attempt/base always yields the same bounded delay.
            assert_eq!(delay, ws_reconnect_delay(attempt, base));
        }
        // Ceiling is bounded even for a very long outage (no unbounded growth).
        let capped = u64::try_from(ws_reconnect_delay(64, base).as_millis()).unwrap();
        assert!(capped >= WS_RECONNECT_MAX_MS);
        assert!(capped <= WS_RECONNECT_MAX_MS + WS_RECONNECT_MAX_MS / 4 + 1);
    }

    fn closed_local_public_ws_source(max_reconnects: u32, backoff_ms: u64) -> WireSource {
        // Reserve a loopback port, then release it: connect attempts are refused quickly
        // and deterministically without any real exchange/network traffic.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let endpoints = BinancePublicEndpoints::from_config(
            WireProtocol::BinanceSpot,
            "BTCUSDT",
            Some(&format!("ws://127.0.0.1:{port}/ws")),
            Some(&format!("http://127.0.0.1:{port}")),
            None,
        )
        .unwrap();
        let mut source = WireSource::public_ws(endpoints, max_reconnects, 100, 5);
        if let WireSource::PublicWs { backoff_ms: base, .. } = &mut source {
            *base = backoff_ms;
        }
        source
    }

    #[test]
    fn phase6_connection_budgets() {
        for retries in [0, 1, 3] {
            for poll in [false, true] {
                let mut ws = closed_local_public_ws_source(retries, 1);
                if poll {
                    loop {
                        match ws.next_frame_poll(Duration::from_millis(10)).unwrap() {
                            FrameStep::Idle => continue,
                            FrameStep::Closed => break,
                            _ => panic!("unexpected frame"),
                        }
                    }
                } else {
                    assert!(ws.next_frame().unwrap().is_none());
                }
                assert!(ws.retry_exhausted());
                assert_eq!(ws.reconnects(), retries + 1);
            }
            for public in [false, true] {
                let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let addr = listener.local_addr().unwrap().to_string();
                let server = thread::spawn(move || {
                    for _ in 0..=retries { drop(listener.accept().unwrap()); }
                });
                let mut tcp = if public { WireSource::public_tcp(&addr, retries, 100, None) }
                    else { WireSource::loopback(&addr, retries, 100) };
                assert!(tcp.next_frame().unwrap().is_none());
                assert!(tcp.retry_exhausted());
                assert_eq!(tcp.reconnects(), retries + 1);
                server.join().unwrap();
            }
        }
    }

    #[test]
    fn clean_close_and_transport_error_share_the_bounded_reconnect_scheduler() {
        let mut source = closed_local_public_ws_source(8, 40);
        let start = Instant::now();
        // Exactly the entry point used by the `Ok(None)` clean-close branch (and, with an
        // error string, by the transport-error branch).
        source.on_ws_session_closed(Some("public WS session closed cleanly".into()));
        let WireSource::PublicWs {
            reconnect_attempt, retry_not_before, last_error, ..
        } = &source
        else {
            panic!("public WS source")
        };
        assert_eq!(*reconnect_attempt, 1);
        assert_eq!(last_error.as_deref(), Some("public WS session closed cleanly"));
        let delay = retry_not_before.unwrap().saturating_duration_since(start);
        assert!(
            delay >= Duration::from_millis(40) && delay <= Duration::from_millis(60),
            "first clean-close backoff {delay:?}"
        );
        // A second scheduler pass (e.g. a gap/abort observed during reconnect wait) keeps
        // escalating the bounded backoff; it can never clear it into an immediate retry.
        source.schedule_ws_reconnect();
        let WireSource::PublicWs { reconnect_attempt, retry_not_before, .. } = &source else {
            panic!("public WS source")
        };
        assert_eq!(*reconnect_attempt, 2);
        let second = retry_not_before
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(second >= Duration::from_millis(80), "second backoff {second:?}");
        // The idle poll gate yields Idle until the window elapses (no hot reconnect).
        let mut idle_steps = 0u32;
        while !source.wait_ws_retry(Duration::from_millis(10)) {
            idle_steps += 1;
            assert!(idle_steps < 200, "retry gate must not spin");
        }
        // Success/generation logic clears the non-rate-limit reconnect state explicitly.
        source.clear_ws_retry();
        let WireSource::PublicWs { reconnect_attempt, retry_not_before, .. } = &source else {
            panic!("public WS source")
        };
        assert_eq!(*reconnect_attempt, 0);
        assert!(retry_not_before.is_none());
    }

    #[test]
    fn refused_public_ws_connect_uses_bounded_backoff_then_closes() {
        let mut source = closed_local_public_ws_source(3, 40);
        let start = Instant::now();
        let mut calls = 0u32;
        let step = loop {
            calls += 1;
            assert!(calls < 100, "public WS poll loop must not spin");
            match source.next_frame_poll(Duration::from_millis(10)).unwrap() {
                FrameStep::Idle => continue,
                other => break other,
            }
        };
        assert!(matches!(step, FrameStep::Closed), "declared reconnect budget closes the feed");
        let elapsed = start.elapsed();
        // 40 + 80 + 160 ms of bounded exponential backoff before the 4th failure closes it.
        assert!(elapsed >= Duration::from_millis(250), "bounded backoff elapsed {elapsed:?}");
        assert!(elapsed < Duration::from_secs(5), "bounded reconnect elapsed {elapsed:?}");
        assert!(calls <= 8, "poll calls={calls}");
        let WireSource::PublicWs { reconnects, retry_not_before, .. } = &source else {
            panic!("public WS source")
        };
        assert_eq!(*reconnects, 4, "one honest confirmed failure per refused attempt");
        assert!(retry_not_before.is_none());
        eprintln!(
            "REFUSED_WS calls={calls} elapsed_ms={} reconnects={reconnects}",
            elapsed.as_millis()
        );
    }

    fn redirect_probe_server(expected_requests: usize) -> (std::net::SocketAddr, TcpListener, std::thread::JoinHandle<()>) {
        // The redirect target is a bound, non-listening socket: any followed redirect shows
        // up as a pending loopback connection in its accept backlog.
        let target = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let target_addr = target.local_addr().unwrap();
        let origin = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let origin_addr = origin.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..expected_requests {
                let (mut socket, _) = origin.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 512];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    target_addr.port()
                );
                socket.write_all(response.as_bytes()).unwrap();
            }
        });
        (origin_addr, target, server)
    }

    fn assert_no_redirect_connection(target: &TcpListener) {
        target.set_nonblocking(true).unwrap();
        match target.accept() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(_) => panic!("public REST followed a redirect to a different endpoint"),
            Err(error) => panic!("redirect target probe failed: {error}"),
        }
    }

    #[test]
    fn public_rest_agents_deny_redirects_and_never_follow_them() {
        let (origin, target, server) = redirect_probe_server(2);
        // 1) The default public HTTP client: a 3xx is visible, and the redirect target is
        //    never contacted.
        let mut client = BinanceHttpClient::new(2_000);
        assert_eq!(client.agent.config().max_redirects(), 0);
        assert!(client.exchange_agent.is_none());
        let error = client
            .get_json(&format!("http://{origin}/api/v3/depth"))
            .expect_err("a redirect body is not a public JSON document");
        assert!(!error.to_string().is_empty());
        assert_eq!(client.report().last_status, Some(302), "3xx surfaced as data, not followed");
        // 2) The refresh snapshot fetch must return the 3xx as data, not follow it.
        let spec = SnapshotFetchSpec {
            url: format!("http://{origin}/api/v3/depth?symbol=BTCUSDT&limit=5"),
            timeout_ms: 2_000,
            protocol: WireProtocol::BinanceSpot,
            instrument: "BTCUSDT".into(),
            snapshot_depth: 5,
            rules: None,
            generation: 1,
        };
        let error = spec.fetch().expect_err("302 is not a usable depth snapshot");
        match error {
            SnapshotFetchError { status, retry_after_ms, detail } => {
                assert_eq!(status, Some(302), "detail={detail}");
                assert!(retry_after_ms.is_none());
                assert!(detail.contains("snapshot HTTP status 302"), "detail={detail}");
            }
        }
        assert_no_redirect_connection(&target);
        server.join().unwrap();
    }

    #[test]
    fn redirect_probe_target_is_really_silent() {
        // Negative control for the probe helper: a direct request to the target does show a
        // connection, so `assert_no_redirect_connection` is not vacuous.
        let target = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = target.local_addr().unwrap();
        let client = std::net::TcpStream::connect(addr).unwrap();
        target.set_nonblocking(true).unwrap();
        assert!(target.accept().is_ok());
        drop(client);
    }
}
