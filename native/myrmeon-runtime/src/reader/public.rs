//! Account-free Reader. A single bounded request owns stdin. Closing the pipe
//! cancels even a blocked network read. Stdout carries selected observations,
//! never a trading cut, raw archive, service token or provider error text.
use super::*;
use std::collections::BTreeSet;
use std::io::{BufRead, Read, Write};

const INVALID: EconError = EconError::Unsupported("invalid public subscription");
const SCOPE: &str = "data:public:read";

pub fn public_stream() -> Result<()> {
    let mut line = String::new();
    let size = std::io::stdin()
        .lock()
        .take(65537)
        .read_line(&mut line)
        .map_err(|_| INVALID)?;
    if size > 65536 || !line.ends_with('\n') {
        return Err(INVALID);
    }
    let request = Json::parse(&line)?;
    std::thread::spawn(|| {
        let _ = std::io::stdin().read(&mut [0]);
        std::process::exit(0);
    });
    observe(&request)
}

fn emit(row: Json) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", row.canonical_string())
        .and_then(|_| out.flush())
        .map_err(|_| INVALID)
}

fn field(channel: ChannelKind) -> &'static str {
    match channel {
        ChannelKind::BookSnapshot | ChannelKind::BookDelta => "DEPTH",
        ChannelKind::Trade | ChannelKind::IndividualTrade => "TRADE",
        ChannelKind::PerpMark => "MARK",
        ChannelKind::PerpIndex => "INDEX",
        ChannelKind::PerpFunding => "FUNDING",
        _ => channel.as_str(),
    }
}

// Public recordings emit the Reader's certified compact levels per side.
// Binance bootstrap snapshot limits do not describe the published stream.
fn recording_depth(request: &Json, source: &str) -> Result<u32> {
    let limit = if source.starts_with("reference:") {
        1 // Quote/trade only. No book is exposed by the reference feed.
    } else {
        myrmeon_core::event::MAX_CUT_DEPTH as u32
    };
    let depth: u32 = request.uint_field("depth")?;
    if !(1..=limit).contains(&depth) {
        return Err(INVALID);
    }
    Ok(depth)
}

fn observe(request: &Json) -> Result<()> {
    request.config_fields(
        "public",
        &[
            "source_id",
            "instrument",
            "depth",
            "channels",
            "loopback",
            "market",
        ],
    )?;
    let source = request.str_field("source_id")?;
    let symbol = request.str_field("instrument")?;
    let depth = recording_depth(request, source)?;
    let fields = request.config_array("channels")?.ok_or(INVALID)?;
    let selected: BTreeSet<_> = fields
        .iter()
        .map(|s| s.as_str().ok_or(INVALID))
        .collect::<Result<_>>()?;
    if selected.is_empty() || fields.len() != selected.len() {
        return Err(INVALID);
    }
    // Only exact numeric loopback addresses or compiled public endpoints.
    let local = request
        .config_str("loopback")?
        .map(|value| {
            value
                .parse::<std::net::SocketAddr>()
                .ok()
                .filter(|a| a.ip().is_loopback() && a.port() != 0)
                .map(|a| a.to_string())
                .ok_or(INVALID)
        })
        .transpose()?;
    #[cfg(feature = "interval")]
    if let Some(venue) = source.strip_prefix("reference:") {
        if !matches!(
            venue,
            "okx-spot" | "okx-swap" | "bybit-spot" | "bybit-linear"
        ) || !selected.iter().all(|c| matches!(*c, "QUOTE" | "TRADE"))
        {
            return Err(INVALID);
        }
        return reference(venue, symbol, &selected, local).map_err(|_| INVALID);
    }
    let protocol = source.strip_prefix("adapter:").ok_or(INVALID)?;
    let mut adapter: Box<dyn ReaderFeed> = if protocol == "polymarket" {
        let url = local
            .map(|addr| format!("ws://{addr}"))
            .unwrap_or_else(|| "OFFICIAL".into());
        let config = ReaderConfig::parse_settings(
            Json::object()
                .set("wire_protocol", Json::str(protocol))
                .set("wire_public_ws", Json::str(url))
                .set("venue", Json::str("polymarket"))
                .set("instrument", Json::str(symbol))
                .set("authorized_scope", Json::str(SCOPE))
                .set("publish_depth", Json::int(depth as i64))
                .set(
                    "polymarket_market",
                    request.get("market").ok_or(INVALID)?.clone(),
                )
                .set("timeline", Json::str("public"))
                .set("interval_ms", Json::int(0))
                .set("raw_dir", Json::str(""))
                .set("ready_file", Json::str(""))
                .set("max_reconnects", Json::int(0)),
            true,
        )?;
        Box::new(crate::polymarket::feed::Feed::observe(&config)?)
    } else {
        if !(2..=40).contains(&symbol.len())
            || !symbol
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err(INVALID);
        }
        let wire = WireProtocol::parse(protocol)?;
        // The host owns retries. Every generation starts with a fresh bridge.
        let feed = match local {
            None => BinanceWireAdapter::public_ws(
                wire,
                symbol,
                SCOPE,
                depth,
                market_adapter::default_snapshot_depth(wire),
                None,
                None,
                0,
                None,
            )?,
            Some(addr) => {
                let sub = Json::object()
                    .set("source_id", Json::str(source))
                    .set("instrument", Json::str(symbol))
                    .set("depth", Json::int(depth as i64))
                    .set("channels", Json::array(fields.clone()));
                let input = market_adapter::WireSource::public_tcp(
                    &addr,
                    0,
                    15000,
                    Some(sub.canonical_string()),
                );
                BinanceWireAdapter::new(wire, symbol, SCOPE, depth, input, 0, 1)?
            }
        };
        Box::new(feed)
    };
    let bindings = adapter.discover();
    if selected
        .iter()
        .any(|s| !bindings.iter().any(|b| field(b.channel) == *s))
    {
        return Err(INVALID);
    }
    let mut book = CowBook::for_wire_protocol(Some(protocol));
    let mut seen = OccurrenceDedup::new(4096);
    let mut recovery = None;
    loop {
        let event = match recovery.take() {
            Some(event) => event,
            None => adapter.next_event()?.ok_or(INVALID)?,
        };
        let channel = field(event.kind);
        if !selected.contains(channel) {
            continue;
        }
        let received = jsonutil::now_ns();
        // Wire decoding permits absent quote sides. A public connection check
        // must never succeed on an empty, crossed or non-positive observation.
        let usable = match &event.payload {
            MarketPayload::Quote {
                bid: Some(b),
                ask: Some(a),
            } => b.is_positive() && a > b,
            MarketPayload::Quote { .. } => false,
            MarketPayload::Trade { price, qty, .. }
            | MarketPayload::IndividualTrade { price, qty, .. }
            | MarketPayload::AggregateTrade { price, qty, .. } => {
                price.is_positive() && qty.is_positive()
            }
            MarketPayload::PerpMark { price } | MarketPayload::PerpIndex { price } => {
                price.is_positive()
            }
            _ => true,
        };
        if !usable || event.continuity.status != QualityStatus::Complete {
            emit(
                Json::object()
                    .set("gap", Json::str(channel))
                    .set("received_at_ns", Json::int(received)),
            )?;
            if channel == "DEPTH" {
                book = CowBook::for_wire_protocol(Some(protocol));
                if adapter.is_public_ws_source() {
                    let binding = bindings
                        .iter()
                        .find(|b| b.channel == ChannelKind::BookSnapshot)
                        .ok_or(INVALID)?;
                    recovery = Some(adapter.snapshot(binding)?);
                } else if protocol == "polymarket" {
                    return Err(INVALID);
                }
                // Local TCP recovery needs a NEW observed snapshot. Do not
                // re-use the adapter's historical snapshot template.
            }
            continue;
        }
        let payload = match &event.payload {
            MarketPayload::Book {
                is_snapshot,
                bids,
                asks,
                update_id,
                ..
            } => {
                let version = if *is_snapshot {
                    book.apply_snapshot(bids, asks)?
                } else {
                    book.apply_delta(bids, asks)?
                };
                let (bids, asks) = CowBook::cut_levels(&version, depth);
                if bids
                    .first()
                    .zip(asks.first())
                    .is_some_and(|(b, a)| b.price >= a.price)
                {
                    return Err(INVALID);
                }
                MarketPayload::Book {
                    image: None,
                    is_snapshot: true,
                    bids,
                    asks,
                    update_id: *update_id,
                }
                .to_json()
            }
            _ if !seen.observe(&event) => continue,
            _ => event.payload.to_json(),
        };
        emit(
            Json::object()
                .set("channel", Json::str(channel))
                .set("received_at_ns", Json::int(received))
                .set(
                    "occurred_at_ns",
                    event.occurred_at_ns.map(Json::int).unwrap_or(Json::Null),
                )
                .set("sequence", Json::int(event.source_sequence as i64))
                .set("payload", payload),
        )?;
    }
}

#[cfg(feature = "interval")]
fn reference(
    venue: &str,
    symbol: &str,
    selected: &BTreeSet<&str>,
    local: Option<String>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::interval_rollover::reference::external;
    use tungstenite::{stream::MaybeTlsStream, Message};
    let okx = venue.starts_with("okx");
    let mut topics = BTreeMap::new();
    let (url, _, _) = external::topic(venue, symbol, false)?;
    let url = local.map(|addr| format!("ws://{addr}")).unwrap_or(url);
    let mut ws = crate::exchange_network::websocket(&url, Duration::from_secs(6))?;
    let timeout = Some(Duration::from_secs(20));
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(timeout)?,
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(timeout)?,
        _ => return Err("unsupported transport".into()),
    }
    for &channel in selected {
        let (_, sub, topic) = external::topic(venue, symbol, channel == "QUOTE")?;
        ws.send(Message::Text(sub.into()))?;
        topics.insert(topic, channel);
    }
    let mut ping = Instant::now();
    let mut sequence = 0;
    let mut last = None;
    let mut recent = BTreeMap::new();
    let mut keys = std::collections::VecDeque::new();
    loop {
        if ping.elapsed() >= Duration::from_secs(15) {
            ws.send(Message::Text(
                if okx { "ping" } else { r#"{"op":"ping"}"# }.into(),
            ))?;
            ping = Instant::now();
        }
        let text = match ws.read()? {
            Message::Text(t) => t,
            Message::Ping(_) => {
                ws.flush()?;
                continue;
            }
            Message::Pong(_) => continue,
            _ => return Err("stream closed".into()),
        };
        if text.as_str() == "pong" {
            continue;
        }
        let received = jsonutil::now_ns();
        let data: serde_json::Value = serde_json::from_str(&text)?;
        if data["event"] == "subscribe" || data["success"] == true {
            continue;
        }
        let topic = if okx {
            &data["arg"]["channel"]
        } else {
            &data["topic"]
        };
        let topic = topic.as_str().ok_or("missing reference topic")?;
        let channel = *topics.get(topic).ok_or("unexpected topic")?;
        let quote = channel == "QUOTE";
        for (key, id, facts, row) in external::observations(&text, symbol, topic, okx, quote)? {
            if quote {
                if let Some((n, prev)) = &last {
                    if id == *n && prev == &facts {
                        continue;
                    }
                    if id <= *n {
                        return Err("quote reset".into());
                    }
                }
                last = Some((id, facts));
            } else {
                if let Some(prev) = recent.get(&key) {
                    if prev != &facts {
                        return Err("conflicting trade".into());
                    }
                    continue;
                }
                recent.insert(key.clone(), facts);
                keys.push_back(key);
                if keys.len() > 4096 {
                    recent.remove(&keys.pop_front().unwrap());
                }
            }
            sequence += 1;
            emit(
                Json::parse(&row.to_string())?
                    .set("channel", Json::str(channel))
                    .set("sequence", Json::int(sequence))
                    .set("received_at_ns", Json::int(received)),
            )?;
        }
    }
}

#[test]
fn public_recording_depth_matches_catalog() {
    let parse = |source: &str, value: Json| {
        recording_depth(&Json::object().set("depth", value), source).ok()
    };
    for source in [
        "adapter:binance-spot",
        "adapter:binance-usdm-perp",
        "adapter:polymarket",
    ] {
        for depth in [1, 7, 20] {
            assert_eq!(parse(source, Json::int(depth)), Some(depth as u32));
        }
        for invalid in [Json::int(-1), Json::int(0), Json::int(21), Json::str("7")] {
            assert_eq!(parse(source, invalid), None);
        }
    }
    assert_eq!(parse("reference:okx-spot", Json::int(1)), Some(1));
    assert_eq!(parse("reference:bybit-linear", Json::int(2)), None);
}
