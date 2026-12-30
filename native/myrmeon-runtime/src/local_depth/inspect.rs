//! Account-free discovery of one pinned synthetic source. No files, account
//! configuration, transports, callbacks or strategy code enter this reader.
use super::*;
use myrmeon_core::{time::TimelineId, Digest};
use std::io::Read;

/// The caller pins the raw envelope independently of the input stream. The
/// separate catalog and revision fingerprints use canonical JSON.
pub fn inspect_reference(input: impl Read, pin: &str) -> Result<Json> {
    const LIMIT: u64 = 1 << 20;
    if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EconError::InvalidInput("expected a SHA-256 pin".into()));
    }
    let mut data = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| EconError::InvalidInput("depth input unreadable".into()))?;
    if data.len() > LIMIT as usize || !Digest::of(&data).hex().eq_ignore_ascii_case(pin) {
        return Err(EconError::Conflict {
            what: "unverified depth input",
        });
    }
    let request = Json::parse(
        std::str::from_utf8(&data)
            .map_err(|_| EconError::InvalidInput("depth input encoding".into()))?,
    )?;
    if request.str_field("schema")? == "local-signal-inspection/1" {
        if request.canonical_bytes() != data {
            return Err(EconError::Unsupported("noncanonical signal request"));
        }
        return simulation::signal::inspect(&request);
    }
    if request.str_field("schema")? == "local-session-inspection/1" {
        return Ok(myrmeon_core::local_series::observe(&request)?
            .set("input_sha256", Json::str(pin.to_ascii_lowercase())));
    }
    request.config_fields(
        "local inspection",
        &["schema", "binding", "as_of_ns", "listings", "rows"],
    )?;
    if request.str_field("schema")? != "local-depth-inspection/1" {
        return Err(EconError::Unsupported("inspection schema"));
    }
    let (catalog, mut reader) = source(&request, DepthRole::Reference)?;
    let definitions = request
        .get("listings")
        .ok_or(EconError::Unsupported("missing listings"))?;
    let size = reader.events.len();
    let mut observations = Vec::with_capacity(size);
    let mut revision = None;
    while let Some(event) = HistoricalMarketAdapter::next_event(&mut reader)? {
        let (bids, asks) = event
            .payload
            .absolute_book()
            .ok_or(EconError::Unsupported("absolute depth required"))?;
        let spread = asks[0].price.checked_sub(bids[0].price)?;
        observations.push(
            Json::object()
                .set("occurrence", Json::str(event.native_occurrence_id))
                .set("generation", Json::int(event.source_generation as i64))
                .set("sequence", Json::int(event.source_sequence as i64))
                .set("available_at_ns", Json::int(event.available_at_ns))
                .set("spread", Json::str(spread.to_canonical())),
        );
        revision.get_or_insert(event.rules_version);
    }
    let rules = revision.ok_or(EconError::Unsupported("empty depth"))?;
    let terms = definitions
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| Digest::of_json(item).hex() == rules)
        })
        .ok_or(EconError::Unsupported("unresolved depth revision"))?;
    Ok(Json::object()
        .set("schema", Json::str("local-depth-observation/1"))
        .set("input_sha256", Json::str(pin.to_ascii_lowercase()))
        .set("catalog_digest", Json::str(catalog.digest().hex()))
        .set("rules_digest", Json::str(rules))
        .set("terms", terms.clone())
        .set(
            "capability",
            MarketDataAdapter::capability(&reader).to_json(),
        )
        .set("binding", reader.binding.to_json())
        .set("as_of_ns", Json::int(request.int_field("as_of_ns")?))
        .set(
            "effective_operations",
            Json::array(vec![Json::str("OBSERVE")]),
        )
        .set("order_reason", Json::str("REFERENCE_ONLY"))
        .set("observations", Json::array(observations)))
}

pub(super) fn catalog_binding(request: &Json) -> Result<(LocalListings, SourceBinding)> {
    let raw = request
        .get("binding")
        .ok_or(EconError::Unsupported("missing binding"))?;
    let binding = SourceBinding::from_json(raw)?;
    if &binding.to_json() != raw || binding.channel != ChannelKind::BookSnapshot {
        return Err(EconError::Unsupported("noncanonical inspection binding"));
    }
    let definitions = request
        .get("listings")
        .ok_or(EconError::Unsupported("missing listings"))?;
    let catalog = LocalListings::read(definitions, Digest::of_json(definitions))?;
    Ok((catalog, binding))
}

pub(super) fn source(request: &Json, role: DepthRole) -> Result<(LocalListings, LocalDepth)> {
    let (catalog, binding) = catalog_binding(request)?;
    let rows = request
        .config_array("rows")?
        .ok_or(EconError::Unsupported("missing depth"))?;
    let at = LogicalTime::new(TimelineId::new("local")?, request.int_field("as_of_ns")?);
    let reader = LocalDepth::load(&catalog, binding, role, at, rows)?;
    Ok((catalog, reader))
}
