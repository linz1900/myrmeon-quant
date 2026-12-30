//! Data-source capabilities compiled into both the live Reader and discovery.
use crate::error::{EconError, Result};
use crate::ids::{InstrumentId, Product, VenueId};
use crate::json::Json;
use crate::market::{AdapterCapability, ChannelKind, SourceBinding};

pub const PREDICTION_SCHEMA: &str = "polymarket-market/1";

/// A sparse native price change contains the modified levels in wire order.
pub fn sparse_outcome_delta(event: &crate::market::NormalizedMarketEvent) -> bool {
    event.schema_version == PREDICTION_SCHEMA && event.kind == ChannelKind::BookDelta
}

pub fn prediction_market_feed(
    instrument: &InstrumentId,
    scope: &str,
    depth: u32,
) -> Result<(AdapterCapability, Vec<SourceBinding>)> {
    let digest = instrument
        .as_str()
        .strip_prefix("pm.")
        .ok_or(EconError::Unsupported(
            "expected Polymarket outcome instrument",
        ))?;
    crate::ids::Digest::parse_hex(digest)?;
    let fields: &[(ChannelKind, &str, &[&str], u32)] = &[
        (
            ChannelKind::BookSnapshot,
            "snap",
            &["bids", "asks"],
            depth,
        ),
        (
            ChannelKind::BookDelta,
            "book",
            &["bids", "asks"],
            depth,
        ),
        (ChannelKind::Trade, "trade", &["price", "qty"], 0),
        (ChannelKind::Quote, "quote", &["bid", "ask"], 0),
    ];
    let cap = AdapterCapability {
        venue: VenueId::new("polymarket")?,
        product: Product::PredictionClaim,
        channels: fields.iter().map(|f| f.0).collect(),
        max_depth: depth,
        supports_history: true,
        schema_version: PREDICTION_SCHEMA.into(),
    };
    let mut bindings = Vec::new();
    for &(kind, suffix, fields, required_depth) in fields {
        let binding = SourceBinding {
            alias: format!("pm-{}-{suffix}", &digest[..40]),
            venue: cap.venue.clone(),
            product: cap.product,
            instrument: instrument.clone(),
            channel: kind,
            schema_version: cap.schema_version.clone(),
            required_depth,
            required_fields: fields.iter().map(|s| s.to_string()).collect(),
            freshness_ns: 0,
            authorized_scope: scope.into(),
        };
        binding.validate()?;
        bindings.push(binding);
    }
    Ok((cap, bindings))
}

pub const BINANCE_SPOT_SCHEMA: &str = "binance-spot-wire/1";
pub const BINANCE_USDM_SCHEMA: &str = "binance-usdm-perp-wire/1";
pub const RULES_VERSION: &str = "binance-wire/1";

/// Wire protocol families the controlled first release supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireProtocol {
    BinanceSpot,
    BinanceUsdMPerp,
}

impl WireProtocol {
    pub fn parse(text: &str) -> Result<WireProtocol> {
        Ok(match text {
            "binance-spot" => WireProtocol::BinanceSpot,
            "binance-usdm-perp" => WireProtocol::BinanceUsdMPerp,
            other => {
                return Err(EconError::InvalidInput(format!(
                    "unknown wire protocol {other}"
                )))
            }
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WireProtocol::BinanceSpot => "binance-spot",
            WireProtocol::BinanceUsdMPerp => "binance-usdm-perp",
        }
    }

    pub fn product(self) -> Product {
        match self {
            WireProtocol::BinanceSpot => Product::Spot,
            WireProtocol::BinanceUsdMPerp => Product::Perpetual,
        }
    }

    pub fn venue(self) -> &'static str {
        match self {
            WireProtocol::BinanceSpot => "binance-spot",
            WireProtocol::BinanceUsdMPerp => "binance-usdm",
        }
    }

    pub fn schema(self) -> &'static str {
        match self {
            WireProtocol::BinanceSpot => BINANCE_SPOT_SCHEMA,
            WireProtocol::BinanceUsdMPerp => BINANCE_USDM_SCHEMA,
        }
    }

    /// Channels this controlled protocol feed actually provides.
    pub fn channels(self) -> Vec<ChannelKind> {
        match self {
            WireProtocol::BinanceSpot => vec![
                ChannelKind::BookSnapshot,
                ChannelKind::BookDelta,
                ChannelKind::Trade,
                ChannelKind::IndividualTrade,
                ChannelKind::Quote,
            ],
            WireProtocol::BinanceUsdMPerp => vec![
                ChannelKind::BookSnapshot,
                ChannelKind::BookDelta,
                ChannelKind::Trade,
                ChannelKind::Quote,
                ChannelKind::PerpMark,
                ChannelKind::PerpIndex,
                ChannelKind::PerpFunding,
            ],
        }
    }

    /// Normative source aliases for this protocol/instrument feed.
    pub fn aliases(self) -> WireAliases {
        match self {
            WireProtocol::BinanceSpot => WireAliases {
                book: "spot-book".into(),
                book_snapshot: "spot-book-snapshot".into(),
                trade: "spot-trade".into(),
                quote: "spot-quote".into(),
                mark: "spot-mark".into(),
                index: "spot-index".into(),
                funding: "spot-funding".into(),
            },
            WireProtocol::BinanceUsdMPerp => WireAliases {
                book: "perp-book".into(),
                book_snapshot: "perp-book-snapshot".into(),
                trade: "perp-trade".into(),
                quote: "perp-quote".into(),
                mark: "perp-mark".into(),
                index: "perp-index".into(),
                funding: "perp-funding".into(),
            },
        }
    }
}

/// Declared alias names for one feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireAliases {
    pub book: String,
    pub book_snapshot: String,
    pub trade: String,
    pub quote: String,
    pub mark: String,
    pub index: String,
    pub funding: String,
}

/// Declared source bindings for one controlled feed. The `authorized_scope` is a data
/// read scope only; it can never grant execution authority.
pub fn source_bindings(
    protocol: WireProtocol,
    instrument: &str,
    authorized_scope: &str,
    required_depth: u32,
) -> Result<Vec<SourceBinding>> {
    let venue = VenueId::new(protocol.venue())?;
    let instrument = InstrumentId::new(instrument)?;
    let aliases = protocol.aliases();
    let schema = protocol.schema().to_string();
    let mut bindings = Vec::new();
    let mut push = |alias: &str, channel: ChannelKind, fields: &[&str], depth: u32| {
        bindings.push(SourceBinding {
            alias: alias.to_string(),
            venue: venue.clone(),
            product: protocol.product(),
            instrument: instrument.clone(),
            channel,
            schema_version: schema.clone(),
            required_fields: fields.iter().map(|field| field.to_string()).collect(),
            required_depth: depth,
            freshness_ns: 0,
            authorized_scope: authorized_scope.to_string(),
        });
    };
    push(
        &aliases.book_snapshot,
        ChannelKind::BookSnapshot,
        &["bids", "asks"],
        required_depth,
    );
    push(
        &aliases.book,
        ChannelKind::BookDelta,
        &["bids", "asks"],
        required_depth,
    );
    push(&aliases.trade, ChannelKind::Trade, &["last_trade_price"], 0);
    if protocol == WireProtocol::BinanceSpot {
        push("spot-individual-trade", ChannelKind::IndividualTrade, &["last_trade_price", "trade_qty"], 0);
    }
    push(
        &aliases.quote,
        ChannelKind::Quote,
        &["best_bid", "best_ask"],
        1,
    );
    if protocol == WireProtocol::BinanceUsdMPerp {
        push(&aliases.mark, ChannelKind::PerpMark, &["mark_price"], 0);
        push(&aliases.index, ChannelKind::PerpIndex, &["index_price"], 0);
        push(
            &aliases.funding,
            ChannelKind::PerpFunding,
            &["funding_rate"],
            0,
        );
    }
    Ok(bindings)
}

/// Capability declaration built from the actual protocol feed.
pub fn capability(protocol: WireProtocol, required_depth: u32) -> Result<AdapterCapability> {
    if required_depth == 0 || required_depth > 20 {
        return Err(EconError::InvalidInput(
            "controlled compact feed depth must be in 1..=20".into(),
        ));
    }
    Ok(AdapterCapability {
        venue: VenueId::new(protocol.venue())?,
        product: protocol.product(),
        channels: protocol.channels(),
        max_depth: required_depth,
        supports_history: true,
        schema_version: protocol.schema().to_string(),
    })
}

pub const PROTOCOLS: [WireProtocol; 2] = [WireProtocol::BinanceSpot, WireProtocol::BinanceUsdMPerp];

/// Expose the bindings the configured Reader can actually construct. The example
/// symbol and read scope are template inputs and never confer market access.
pub fn wire_catalog() -> Result<Json> {
    let mut adapters = Vec::new();
    for protocol in PROTOCOLS {
        let depth = crate::event::MAX_CUT_DEPTH as u32;
        let cap = capability(protocol, depth)?;
        let bindings = source_bindings(protocol, "SYMBOL", "catalog:read", depth)?;
        adapters.push(catalog_entry(
            &format!("{}-controlled", protocol.as_str()),
            protocol.as_str(),
            cap,
            bindings,
        ));
    }
    let example = InstrumentId::new(format!("pm.{}", "0".repeat(64)))?;
    let (cap, bindings) =
        prediction_market_feed(&example, "catalog:read", crate::event::MAX_CUT_DEPTH as u32)?;
    adapters.push(catalog_entry("polymarket","polymarket",cap,bindings)
        .set("declaration",Json::str("Discover the market and outcome to obtain the exact instrument and source aliases.")));
    Ok(Json::array(adapters))
}

fn catalog_entry(
    adapter_id: &str,
    protocol: &str,
    cap: AdapterCapability,
    bindings: Vec<SourceBinding>,
) -> Json {
    let aliases = bindings
        .into_iter()
        .map(|binding| {
            use crate::strategy::builtins::{field_channels, raw_fields, required_book_depth};
            let mut available_fields = binding.required_fields.clone();
            for field in raw_fields().filter(|field| field_channels(field).contains(&binding.channel)
                && required_book_depth(field) <= binding.required_depth
                && (protocol != "polymarket" || !matches!(field.as_str(), "aggressor_side" | "aggregate_trade_qty"))) {
                if !available_fields.contains(&field) {
                    available_fields.push(field);
                }
            }
            let entry = Json::object()
                .set("alias", Json::str(binding.alias))
                .set("channel", Json::str(binding.channel.as_str()))
                .set(
                    "required_fields",
                    Json::array(binding.required_fields.into_iter().map(Json::str).collect()),
                )
                .set("required_depth", Json::int(binding.required_depth as i64))
                .set("data_only", Json::Bool(true))
                .set("available_fields", Json::array(available_fields.into_iter().map(Json::str).collect()));
            match (protocol, binding.channel) {
                ("binance-spot" | "binance-usdm-perp", ChannelKind::Trade) => entry
                    .set("wire_stream", Json::str("<symbol>@aggTrade"))
                    .set("granularity", Json::str("AGGREGATE"))
                    .set("historical_granularity_check", Json::str("Require aggregate_trade_qty when individual versus aggregate matters. Older TRADE payloads have unspecified granularity.")),
                ("binance-spot", ChannelKind::IndividualTrade) => entry
                    .set("wire_stream", Json::str("<symbol>@trade"))
                    .set("granularity", Json::str("INDIVIDUAL"))
                    .set("reader_option", Json::str("wire_subscribe: <lowercase-symbol>@trade")),
                _ => entry,
            }
        })
        .collect();
    Json::object()
        .set("adapter_id", Json::str(adapter_id))
        .set("kind", Json::str("WIRE"))
        .set("wire_protocol", Json::str(protocol))
        .set("venue", Json::str(cap.venue.as_str()))
        .set("product", Json::str(cap.product.as_str()))
        .set("schema_version", Json::str(cap.schema_version))
        .set(
            "channels",
            Json::array(cap.channels.iter().map(|c| Json::str(c.as_str())).collect()),
        )
        .set("max_depth", Json::int(cap.max_depth as i64))
        .set("supports_history", Json::Bool(cap.supports_history))
        .set("source_aliases", Json::array(aliases))
        .set(
            "declaration",
            Json::str("Controlled data adapter; read scope required."),
        )
}
