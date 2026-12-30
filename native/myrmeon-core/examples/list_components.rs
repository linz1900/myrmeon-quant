//! `list_components` - deterministic component/market discovery for the management MCP
//! facade (supplement MC/1, MC-02; directive section 21 MCP).
//!
//! Emits ONE canonical JSON document on stdout describing exactly what this build
//! registers:
//!
//! * every static `ComponentDescriptor` from `myrmeon_core::strategy::builtins::registry()`
//!   (id/version/implementation digest/parameters/input ports/output unit/precision/
//!   update channels/warmup/state schema/restore policy/resources),
//! * the raw market-field catalog (`field` -> unit + declared channels),
//! * every `ChannelKind` with its product specificity,
//! * the declared controlled market-adapter catalog (wire protocols + historical
//!   formats) with per-adapter channel coverage, source aliases and unsupported
//!   channels,
//! * the SHA-256 of the actual runtime adapter sources this catalog was declared
//!   against, so a consumer can detect drift between the declaration and the build.
//!
//! There are NO timestamps and no randomness: the output is canonical and byte-stable
//! for a given build (the MCP probe relies on this for discovery determinism).
//!
//! Usage: `list_components` (no arguments; stdout = canonical JSON, exit 0)
//!        `list_components --pretty` (same document, then a second pretty line for a
//!        human; machine consumers must use the first line)
//!
//! This is a read-only example binary: it opens no network socket, executes no
//! strategy and never touches the economic path.


use myrmeon_core::component::{ComponentDescriptor, ComponentUnit, InputPortSpec};
use myrmeon_core::json::{digest_json, Json};
use myrmeon_core::strategy::builtins;
use myrmeon_core::ChannelKind;
use myrmeon_core::{CONTRACT_REVISION, PROFILE};

const DISCOVERY_SCHEMA: &str = "myrmeon-mcp-discovery/1";

fn unit_json(unit: ComponentUnit) -> Json {
    Json::str(unit.as_str())
}

fn ports_json(ports: &[InputPortSpec]) -> Json {
    Json::array(
        ports
            .iter()
            .map(|port| {
                Json::object()
                    .set("name", Json::str(port.name.clone()))
                    .set("required", Json::Bool(port.required))
                    .set(
                        "accepted_units",
                        Json::array(
                            port.accepted_units
                                .iter()
                                .map(|u| Json::str(u.as_str()))
                                .collect(),
                        ),
                    )
                    .set(
                        "accepted_channels",
                        Json::array(
                            port.accepted_channels
                                .iter()
                                .map(|c| Json::str(c.as_str()))
                                .collect(),
                        ),
                    )
            })
            .collect(),
    )
}

fn descriptor_json(descriptor: &ComponentDescriptor) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-component-descriptor/1"))
        .set("component_id", Json::str(descriptor.component_id.clone()))
        .set("semantic_version", Json::str(descriptor.semantic_version.clone()))
        .set(
            "implementation_digest",
            Json::str(descriptor.implementation_digest.hex()),
        )
        .set("descriptor_digest", Json::str(descriptor.digest().hex()))
        .set("parameters_schema", descriptor.parameters_schema.clone())
        .set("input_ports", ports_json(&descriptor.input_ports))
        .set(
            "output",
            Json::object()
                .set("unit", unit_json(descriptor.output_unit))
                .set(
                    "precision_digits",
                    Json::int(descriptor.output_precision_digits as i64),
                ),
        )
        .set(
            "update_channels",
            Json::array(
                descriptor
                    .update_channels
                    .iter()
                    .map(|c| Json::str(c.as_str()))
                    .collect(),
            ),
        )
        .set("warmup_samples", Json::int(descriptor.warmup_samples as i64))
        .set(
            "state",
            Json::object()
                .set(
                    "schema_version",
                    Json::str(descriptor.state_schema_version.clone()),
                )
                .set("restore_policy", Json::str(descriptor.restore_policy.clone()))
                .set(
                    "max_state_bytes",
                    Json::int(descriptor.max_state_bytes as i64),
                ),
        )
        .set(
            "resources",
            Json::object().set(
                "max_work_per_event",
                Json::int(descriptor.max_work_per_event as i64),
            ),
        )
}

/// Every channel kind known to the frozen market contract, in a fixed order.
const ALL_CHANNELS: &[(ChannelKind, &str)] = &[
    (ChannelKind::BookSnapshot, "full depth snapshot of one instrument"),
    (ChannelKind::BookDelta, "incremental depth update"),
    (ChannelKind::Trade, "default public trade stream; Binance aggTrade on current Readers"),
    (ChannelKind::IndividualTrade, "individual Binance match from Spot wire or Spot/USD-M history"),
    (ChannelKind::Quote, "best bid/ask quote (book ticker)"),
    (ChannelKind::PerpMark, "perpetual mark price"),
    (ChannelKind::PerpIndex, "perpetual index price"),
    (ChannelKind::PerpFunding, "perpetual funding rate"),
    (ChannelKind::PerpOpenInterest, "perpetual open interest"),
    (ChannelKind::Observation, "historical observation row (close/volume)"),
];

/// Declared historical adapter formats (replay boundary; the same typed
/// `NormalizedMarketEvent` consumption path).
const HISTORICAL_FORMATS: &[(&str, &str, &[ChannelKind])] = &[
    (
        "SYNTHETIC_SPOT_BOOK_JSONL",
        "synthetic spot book fixture (JSONL)",
        &[ChannelKind::BookSnapshot],
    ),
    (
        "SYNTHETIC_SPOT_OBSERVATION_JSONL",
        "synthetic spot observation fixture (JSONL)",
        &[ChannelKind::Observation],
    ),
    (
        "B13_BINANCE_BOOK_DATASET",
        "legacy b13 Binance book dataset (oracle path)",
        &[ChannelKind::BookSnapshot],
    ),
    (
        "B13_FUNDING_OBSERVATION_JSONL",
        "legacy b13 funding observation JSONL",
        &[ChannelKind::PerpFunding],
    ),
    (
        "NORMALIZED_MARKET_EVENT_JSONL",
        "Recorded typed Reader events with verified native occurrence digests and availability clocks",
        &[ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Trade, ChannelKind::IndividualTrade, ChannelKind::Quote,
          ChannelKind::PerpMark, ChannelKind::PerpIndex, ChannelKind::PerpFunding, ChannelKind::PerpOpenInterest, ChannelKind::Observation],
    ),
    (
        "NORMALIZED_MARKET_EVENT_PARQUET",
        "sealed typed Reader events with original occurrence and availability clocks",
        ALL_TYPED_CHANNELS,
    ),
    (
        "BINANCE_TRADES_ZIP",
        "public Binance Spot or USD-M trades archive, one individual print per row; modeled visibility",
        &[ChannelKind::IndividualTrade],
    ),
    (
        "BINANCE_AGG_TRADES_ZIP",
        "public Binance Spot or USD-M aggTrades archive, one aggregate per row; modeled visibility",
        &[ChannelKind::Trade],
    ),
];

const ALL_TYPED_CHANNELS: &[ChannelKind] = &[
    ChannelKind::BookSnapshot, ChannelKind::BookDelta, ChannelKind::Trade, ChannelKind::IndividualTrade,
    ChannelKind::Quote, ChannelKind::PerpMark, ChannelKind::PerpIndex, ChannelKind::PerpFunding,
    ChannelKind::PerpOpenInterest, ChannelKind::Observation,
];

fn runtime_adapter_sources() -> Json {
    let inputs: &[(&str,&[u8])] = &[
        ("native/myrmeon-runtime/src/market_adapter.rs", include_bytes!("../../myrmeon-runtime/src/market_adapter.rs")),
        ("native/myrmeon-runtime/src/historical_adapter.rs", include_bytes!("../../myrmeon-runtime/src/historical_adapter.rs")),
        ("native/myrmeon-runtime/src/historical_adapter/binance_trade.rs", include_bytes!("../../myrmeon-runtime/src/historical_adapter/binance_trade.rs")),
        ("native/myrmeon-core/src/wire_capabilities.rs", include_bytes!("../src/wire_capabilities.rs")),
    ];
    Json::object().set("declared_against", Json::array(inputs.iter().map(|(path, bytes)|
        Json::object().set("file",Json::str(*path)).set("sha256",Json::str(myrmeon_core::ids::Digest::of(bytes).hex()))
    ).collect()))
}

fn channels_json() -> Json {
    Json::array(
        ALL_CHANNELS
            .iter()
            .map(|(channel, description)| {
                let supported: Vec<Json> = myrmeon_core::wire_capabilities::PROTOCOLS.iter()
                    .filter(|adapter| adapter.channels().contains(channel))
                    .map(|adapter| Json::str(format!("{}-controlled",adapter.as_str())))
                    .collect();
                Json::object()
                    .set("channel", Json::str(channel.as_str()))
                    .set("product_specific", Json::Bool(channel.is_product_specific()))
                    .set("description", Json::str(*description))
                    .set(
                        "supported_by_controlled_wire_adapters",
                        Json::array(supported),
                    )
            })
            .collect(),
    )
}

fn adapters_json() -> Json {
    let wire = myrmeon_core::wire_capabilities::wire_catalog().expect("builtin wire catalog");
    let historical: Vec<Json> = HISTORICAL_FORMATS
        .iter()
        .map(|(format, description, channels)| {
            Json::object()
                .set("adapter_id", Json::str(format!("historical-{}", format.to_lowercase())))
                .set("kind", Json::str("HISTORICAL"))
                .set("format", Json::str(*format))
                .set("description", Json::str(*description))
                .set("supports_history", Json::Bool(true))
                .set(
                    "channels",
                    Json::array(
                        channels
                            .iter()
                            .map(|c| Json::str(c.as_str()))
                            .collect(),
                    ),
                )
                .set(
                    "note",
                    Json::str(
                        "the concrete channel/schema/depth comes from the declared \
                         per-feed SourceBinding; it is validated at install",
                    ),
                )
        })
        .collect();
    Json::object()
        .set("wire", wire)
        .set("historical", Json::array(historical))
        .set(
            "unsupported_channels",
            Json::array(vec![
                Json::object()
                    .set("channel", Json::str(ChannelKind::PerpOpenInterest.as_str()))
                    .set(
                        "reason",
                        Json::str(
                            "no controlled adapter declares this channel; the contract \
                             forbids inventing it",
                        ),
                    ),
            ]),
        )
}

fn discovery_document() -> Result<Json, String> {
    let registry = builtins::registry().map_err(|e| format!("registry: {e}"))?;
    let descriptors = registry.descriptors();
    let component_jsons: Vec<Json> = descriptors.iter().map(descriptor_json).collect();
    let registry_digest = digest_json(&Json::array(component_jsons.clone()));

    let fields: Vec<Json> = builtins::raw_fields()
        .map(|field| {
            let unit = builtins::field_unit(&field)
                .ok_or_else(|| format!("known field {field} has no declared unit"))?;
            let channels = builtins::field_channels(&field);
            let depth = builtins::required_book_depth(&field);
            Ok(Json::object()
                .set("field", Json::str(field))
                .set("unit", Json::str(unit.as_str()))
                .set("minimum_ladder_depth", Json::int(i64::from(depth)))
                .set(
                    "channels",
                    Json::array(channels.iter().map(|c| Json::str(c.as_str())).collect()),
                )
                .set("default_value", Json::Null)
                .set(
                    "missing_semantics",
                    Json::str("UNKNOWN (never defaulted to zero)"),
                ))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let catalog = Json::object()
        .set(
            "components",
            Json::array(component_jsons),
        )
        .set("known_raw_fields", Json::array(fields))
        .set("market_channels", channels_json())
        .set("adapters", adapters_json())
        .set("runtime_adapter_sources", runtime_adapter_sources());
    let catalog_digest = digest_json(&catalog);
    Ok(Json::object()
        .set("schema", Json::str(DISCOVERY_SCHEMA))
        .set("profile", Json::str(PROFILE))
        .set("contract_revision", Json::str(CONTRACT_REVISION))
        .set("discovery_mode", Json::str("STATIC_REGISTRY"))
        .set("builtin_value_numeric_context", Json::str("exact-fixed-1e-8"))
        .set("builtin_value_scale", Json::str(builtins::BUILTIN_VALUE_SCALE.to_string()))
        .set("component_count", Json::int(descriptors.len() as i64))
        .set(
            "registry_digest",
            Json::str(myrmeon_core::sha256::hex(&registry_digest)),
        )
        .set(
            "catalog_digest",
            Json::str(myrmeon_core::sha256::hex(&catalog_digest)),
        )
        .set("catalog", catalog)
        .set(
            "component_versions",
            Json::array(
                builtins::component_versions()
                    .into_iter()
                    .map(|(id, version)| {
                        Json::object()
                            .set("component_id", Json::str(id))
                            .set("semantic_version", Json::str(version))
                    })
                    .collect(),
            ),
        ))
}

fn main() {
    let mut pretty = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--pretty" => pretty = true,
            other => {
                eprintln!("unknown argument {other}");
                eprintln!("usage: list_components [--pretty]");
                std::process::exit(2);
            }
        }
    }
    match discovery_document() {
        Ok(document) => {
            println!("{}", document.canonical_string());
            if pretty {
                eprintln!("{}", document.canonical_string());
            }
            if !document.get("catalog").is_some() {
                eprintln!("internal error: empty discovery catalog");
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("list_components failed: {error}");
            std::process::exit(1);
        }
    }
}
