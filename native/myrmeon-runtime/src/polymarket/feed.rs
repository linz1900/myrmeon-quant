use super::{invalid, market_outcomes, OutcomeAsset};
use crate::market_adapter::{RawArchive, RawInput};
use crate::reader::ReaderConfig;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::Level;
use myrmeon_core::fixed::{Price, Qty};
use myrmeon_core::ids::{Digest, Side};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    AdapterCapability, ChannelKind, Continuity, MarketDataAdapter, MarketPayload,
    NormalizedMarketEvent, QualityStatus, SourceBinding,
};
use myrmeon_core::time::{LogicalTime, TimelineId};
use std::collections::{BTreeSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::Message;

pub const PUBLIC_WS: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";
pub use myrmeon_core::wire_capabilities::PREDICTION_SCHEMA as SCHEMA;

enum Source {
    Recorded(BufReader<File>),
    Socket {
        url: String,
        socket: Option<Box<crate::exchange_network::PublicWebSocket>>,
        last_ping: Instant,
        reconnects_left: u32,
    },
}

// Managed readers share a single subscription and reception timestamp. Failure
// of either decoder retires the pair. Recovery always creates fresh cursors.
type Frame = (String, i64, i64);
pub(crate) enum PairLink {
    Single,
    Socket([String; 2], std::sync::mpsc::SyncSender<Frame>),
    Mirror(std::sync::mpsc::Receiver<Frame>),
}
pub(crate) struct PairInput {
    pub link: PairLink,
    pub refresh: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub generation:u64,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub end_ns: i64,
}
impl PairInput {
    fn done(&self) -> bool {
        self.refresh.load(std::sync::atomic::Ordering::Acquire)!=self.generation ||
            self.cancel.load(std::sync::atomic::Ordering::Acquire) || crate::jsonutil::now_ns() >= self.end_ns
    }
}

pub struct Feed {
    pub(crate) pair: Option<PairInput>,
    claim: OutcomeAsset,
    siblings: BTreeSet<String>,
    capability: AdapterCapability,
    bindings: Vec<SourceBinding>,
    source: Source,
    timeline: TimelineId,
    generation: u64,
    sequence: u64,
    cursor: super::nex::Cursor,
    have_baseline: bool,
    reconnect_attempt: u32,
    connection_attempts: u64,
    retry_exhausted: bool,
    claim_sha256: String,
    rules: String,
    pending: VecDeque<NormalizedMarketEvent>,
    raw: Option<RawInput>,
    capture_end: Option<Instant>,
}

impl Feed {
    pub fn new(c: &ReaderConfig, archive: &RawArchive) -> Result<Self> {
        Self::open(c, Some(archive.input()))
    }

    pub(crate) fn observe(c: &ReaderConfig) -> Result<Self> {
        Self::open(c, None)
    }

    fn open(c: &ReaderConfig, raw: Option<RawInput>) -> Result<Self> {
        let market = c
            .polymarket_market
            .as_ref()
            .ok_or_else(|| invalid("Gamma market binding required"))?;
        let outcomes = market_outcomes(market)?;
        let claim = outcomes
            .iter()
            .find(|a| a.instrument.as_str() == c.instrument)
            .cloned()
            .ok_or_else(|| invalid("instrument does not belong to this market"))?;
        if c.venue != "polymarket" {
            return Err(invalid("Reader venue mismatch"));
        }
        let (capability, bindings) = myrmeon_core::wire_capabilities::prediction_market_feed(
            &claim.instrument,
            &c.authorized_scope,
            c.publish_depth,
        )?;
        let source = match &c.wire_public_ws {
            Some(url) => {
                let url = if url == "OFFICIAL" { PUBLIC_WS } else { url };
                if url != PUBLIC_WS
                    && !url.starts_with("ws://127.0.0.1:")
                    && !url.starts_with("ws://[::1]:")
                {
                    return Err(invalid(
                        "expected the public market channel or a loopback fixture",
                    ));
                }
                Source::Socket {
                    url: url.to_owned(),
                    socket: None,
                    last_ping: Instant::now(),
                    reconnects_left: c.max_reconnects,
                }
            }
            None if c.wire_public_addr.is_none() && c.wire_loopback_addr.is_none() => {
                Source::Recorded(BufReader::new(
                    File::open(&c.dataset).map_err(|e| invalid(&e.to_string()))?,
                ))
            }
            _ => return Err(invalid("unsupported market transport")),
        };
        let claim_sha256 = Digest::of_json(market).hex();
        Ok(Self {
            pair: None,
            claim,
            siblings: outcomes.into_iter().map(|o| o.asset_id).collect(),
            capability,
            bindings,
            source,
            timeline: TimelineId::new(&c.timeline)?,
            generation: c.source_generation,
            sequence: c.start_sequence.saturating_sub(1),
            cursor: Default::default(),
            have_baseline: false,
            reconnect_attempt: 0,
            connection_attempts: 0,
            retry_exhausted: false,
            rules: claim_sha256.clone(),
            claim_sha256,
            pending: VecDeque::new(),
            raw,
            capture_end: c.capture_duration_ms.map(|ms| Instant::now() + Duration::from_millis(ms)),
        })
    }

    pub(crate) fn restart_book_stream(&mut self) -> Result<bool> {
        if self.pair.is_some() {return Err(invalid("managed book gap requires paired resubscription"));}
        let Source::Socket { socket, reconnects_left, .. } = &mut self.source else {
            return Ok(false);
        };
        if *reconnects_left == 0 {
            self.retry_exhausted = true;
            return Ok(false);
        }
        self.generation = self.generation.checked_add(1)
            .ok_or(EconError::Overflow("Polymarket source counter"))?;
        *socket = None;
        if *reconnects_left != u32::MAX {
            *reconnects_left -= 1;
        }
        self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
        self.cursor = Default::default();
        self.have_baseline = false;
        self.pending.clear();
        Ok(true)
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
    pub(crate) fn transport(&self) -> &'static str {
        match &self.source {
            Source::Recorded(_) => "polymarket-recorded",
            Source::Socket { url, .. } if url == PUBLIC_WS => "polymarket-public-wss",
            Source::Socket { .. } => "polymarket-loopback-ws",
        }
    }
    pub(crate) fn metrics(&self) -> Json {
        Json::object()
            .set("transport", Json::str(self.transport()))
            .set("connection_attempts", Json::int(self.connection_attempts as i64))
            .set("retry_exhausted", Json::Bool(self.retry_exhausted))
            .set("condition_id", Json::str(&self.claim.condition))
            .set("asset_id", Json::str(&self.claim.asset_id))
            .set("generation", Json::int(self.generation as i64))
            .set("last_sequence", Json::int(self.sequence as i64))
    }

    fn push(
        &mut self,
        kind: ChannelKind,
        payload: MarketPayload,
        id: String,
        occurred: i64,
        received: i64,
        available: i64,
        gap: Option<&str>,
    ) -> Result<()> {
        let binding = self
            .bindings
            .iter()
            .find(|b| b.channel == kind)
            .ok_or_else(|| invalid("undeclared channel"))?
            .clone();
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(EconError::Overflow("Polymarket source counter"))?;
        let event = NormalizedMarketEvent {
            binding,
            kind,
            schema_version: SCHEMA.into(),
            native_occurrence_id: id,
            source_sequence: self.sequence,
            source_generation: self.generation,
            occurred_at_ns: Some(occurred),
            received_at_ns: received,
            available_at_ns: available,
            logical_time: LogicalTime::new(self.timeline.clone(), occurred),
            provenance: format!("polymarket-market:{}", self.claim.condition),
            rules_version: self.rules.clone(),
            continuity: gap.map_or_else(Continuity::complete, |s| Continuity {
                status: QualityStatus::Gap,
                reason: s.to_owned(),
            }),
            payload,
        };
        event.validate()?;
        self.pending.push_back(event);
        Ok(())
    }

    fn gap(
        &mut self,
        reason: &str,
        occurred: i64,
        received: i64,
        available: i64,
        id: String,
    ) -> Result<()> {
        self.cursor = Default::default();
        self.have_baseline = false;
        self.push(
            ChannelKind::BookDelta,
            MarketPayload::Book {
                image: None,
                is_snapshot: false,
                bids: vec![],
                asks: vec![],
                update_id: None,
            },
            id,
            occurred,
            received,
            available,
            Some(reason),
        )
    }

    fn decode(&mut self, row: &Json, recv: i64, avail: i64) -> Result<()> {
        if let Some(version) = row.get("version") {
            if version.as_str() != Some(self.claim.version.as_str()) {
                return Err(invalid(
                    "Gamma and market message disagree on protocol version",
                ));
            }
        }
        let kind = row.str_field("event_type").or_else(|_| {
            if row.get("bids").is_some() && row.get("asks").is_some() {
                Ok("book")
            } else {
                Err(invalid("missing event_type"))
            }
        })?;
        if matches!(kind, "new_market" | "market_resolved")
            && row.str_field("market").ok() != Some(self.claim.condition.as_str())
        {
            return Ok(()); // Lifecycle broadcast for a different condition. Raw retains it.
        }
        if row.str_field("market")?.to_ascii_lowercase() != self.claim.condition {
            return Err(invalid("wrong condition on subscribed channel"));
        }
        let t = row
            .get("timestamp")
            .and_then(|v| {
                v.as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| v.as_i64())
            })
            .filter(|n| *n >= 0)
            .and_then(|n| n.checked_mul(1_000_000))
            .ok_or_else(|| invalid("invalid event timestamp"))?;
        if recv < t || avail < recv {
            return Err(invalid(
                "source, receipt and availability clock ordering cannot be verified",
            ));
        }
        let id = Digest::of_json(row).hex();
        if kind == "market_resolved" {
            return self.gap("MARKET_RESOLVED_VERIFY_PAYOUT", t, recv, avail, id);
        }
        if kind == "new_market" {
            return Ok(());
        }
        if kind == "price_change" {
            let mut bids = Vec::new();
            let mut asks = Vec::new();
            let mut own_changes = Vec::new();
            let mut cursor = self.cursor.clone();
            let changes = row
                .get("price_changes")
                .and_then(Json::as_array)
                .ok_or_else(|| invalid("price_changes missing"))?;
            for change in changes {
                let token = change.str_field("asset_id")?;
                if !self.siblings.contains(token) {
                    return Err(invalid("price change for an unrelated asset"));
                }
                if token != self.claim.asset_id {
                    continue;
                }
                if self.have_baseline {
                    match cursor.accept(change, false) {
                        Ok(false) => continue,
                        Err(reason) => return self.gap(reason, t, recv, avail, id),
                        Ok(true) => {}
                    }
                }
                own_changes.push(change.clone());
                let level = level(change, true)?;
                match change.str_field("side")? {
                    "BUY" => bids.push(level),
                    "SELL" => asks.push(level),
                    _ => return Err(invalid("unknown side")),
                }
            }
            if bids.is_empty() && asks.is_empty() {
                return Ok(());
            }
            let id = Digest::of_json(&Json::array(vec![
                Json::str(&self.claim.asset_id),
                Json::int(t),
                Json::array(own_changes),
            ]))
            .hex();
            if !self.have_baseline {
                return self.gap("POLYMARKET_BOOK_SNAPSHOT_REQUIRED", t, recv, avail, id);
            }
            self.cursor = cursor;
            return self.push(
                ChannelKind::BookDelta,
                MarketPayload::Book {
                    image: None,
                    is_snapshot: false,
                    bids,
                    asks,
                    update_id: None,
                },
                id,
                t,
                recv,
                avail,
                None,
            );
        }
        let token = row.str_field("asset_id")?;
        if !self.siblings.contains(token) {
            return Err(invalid("unrelated outcome asset"));
        }
        if token != self.claim.asset_id {
            return Ok(());
        }
        let payload = match kind {
            "book" => {
                let levels = |key: &str| -> Result<Vec<Level>> {
                    row.get(key)
                        .and_then(Json::as_array)
                        .ok_or_else(|| invalid("book side missing"))?
                        .iter()
                        .map(|l| level(l, false))
                        .collect()
                };
                let mut bids = levels("bids")?;
                let mut asks = levels("asks")?;
                // The raw archive retains exchange ordering. Typed levels are best-first.
                bids.sort_by_key(|level| std::cmp::Reverse(level.price));
                asks.sort_by_key(|level| level.price);
                if bids.windows(2).chain(asks.windows(2)).any(|pair| pair[0].price == pair[1].price) {
                    return Err(invalid("snapshot contains a duplicate price level"));
                }
                // Reader validates the complete ladder and emits a typed gap on a crossed book.
                match self.cursor.accept(row, true) {
                    Ok(false) => return Ok(()),
                    Err(reason) => return self.gap(reason, t, recv, avail, id),
                    Ok(true) => {}
                }
                if let Some(tick) = row.get("tick_size") {
                    self.rules = format!("pm.tick:{}", tick.as_str().unwrap_or("<missing>"));
                }
                self.have_baseline = true;
                self.reconnect_attempt = 0;
                MarketPayload::Book {
                    image: None,
                    is_snapshot: true,
                    bids,
                    asks,
                    update_id: None,
                }
            }
            "last_trade_price" => {
                let l = level(row, false)?;
                let side = match row.str_field("side")? {
                    "BUY" => Side::Buy,
                    "SELL" => Side::Sell,
                    _ => return Err(invalid("unknown trade side")),
                };
                MarketPayload::Trade {
                    price: l.price,
                    qty: l.qty,
                    side: Some(side),
                }
            }
            "best_bid_ask" => MarketPayload::Quote {
                bid: Some(Price::parse(row.str_field("best_bid")?)?),
                ask: Some(Price::parse(row.str_field("best_ask")?)?),
            },
            "tick_size_change" => {
                let tick = row.str_field("new_tick_size").unwrap_or("<missing>");
                self.rules = format!("pm.tick:{tick}");
                return self.gap("POLYMARKET_TICK_SIZE_CHANGED", t, recv, avail, id);
            }
            _ => return self.gap("POLYMARKET_UNRECOGNIZED_MARKET_MESSAGE", t, recv, avail, id),
        };
        if kind == "last_trade_price" {
            let native = row
                .get("trade_id")
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| format!("trade:{s}"))
                .or_else(|| {
                    let tx = row.get("transaction_hash")?.as_str()?;
                    if tx.len() != 66
                        || !tx.starts_with("0x")
                        || !tx.as_bytes()[2..].iter().all(u8::is_ascii_hexdigit)
                    {
                        return None;
                    }
                    let index = row.get("log_index")?;
                    let index =
                        index
                            .as_i64()
                            .and_then(|n| u64::try_from(n).ok())
                            .or_else(|| {
                                let n = index.as_str()?;
                                n.strip_prefix("0x")
                                    .and_then(|h| u64::from_str_radix(h, 16).ok())
                                    .or_else(|| n.parse().ok())
                            })?;
                    Some(format!("log:{}:{index}", tx.to_ascii_lowercase()))
                });
            // Two genuine prints may have identical amount, price, millisecond and transaction.
            // Preserve each wire observation; an ambiguous one cannot claim a unique economic trigger.
            let certain = native.is_some();
            let occurrence = native.unwrap_or_else(|| {
                format!("unidentified:{id}:{}:{}", self.generation, self.sequence)
            });
            self.push(payload.channel(), payload, occurrence, t, recv, avail, None)?;
            if !certain {
                self.pending.back_mut().expect("just enqueued").continuity = Continuity {
                    status: QualityStatus::Partial,
                    reason: "POLYMARKET_TRADE_IDENTITY_UNAVAILABLE".into(),
                };
            }
            return Ok(());
        }
        self.push(payload.channel(), payload, id, t, recv, avail, None)
    }

    fn next_input(&mut self, assets: Option<&[String]>) -> Result<Option<Frame>> {
        match self.read_input(assets) {
            Err(error @ EconError::InvalidInput(_)) if self.pair.is_none() && self.restart_book_stream()? => {
                let at = crate::jsonutil::now_ns();
                self.gap(&format!("POLYMARKET_WS_DISCONNECTED: {error}"), at, at, at,
                         format!("disconnect:{}", self.generation))?;
                Ok(Some((String::new(), at, at)))
            }
            result => result,
        }
    }

    fn read_input(&mut self, assets: Option<&[String]>) -> Result<Option<Frame>> {
        match &mut self.source {
            Source::Recorded(reader) => {
                let mut line = String::new();
                if reader
                    .read_line(&mut line)
                    .map_err(|e| invalid(&e.to_string()))?
                    == 0
                {
                    return Ok(None);
                }
                let item = Json::parse(line.trim_end())?;
                let received = item.int_field("received_at_ns")?;
                let available = item.int_field("available_at_ns")?;
                Ok(Some((
                    item.str_field("text")?.to_owned(),
                    received,
                    available,
                )))
            }
            Source::Socket {
                url,
                socket,
                last_ping,
                ..
            } => {
                if socket.is_none() && self.reconnect_attempt > 0 {
                    let delay = crate::market_adapter::ws_reconnect_delay(self.reconnect_attempt, 250);
                    std::thread::sleep(self.capture_end.map_or(delay, |end| {
                        delay.min(end.saturating_duration_since(Instant::now()))
                    }));
                }
                let timeout = |end: Instant| {
                    end.saturating_duration_since(Instant::now()).min(Duration::from_secs(5))
                };
                let connect_timeout = self.capture_end.map_or(Duration::from_secs(5), timeout);
                if connect_timeout.is_zero() {
                    return Ok(None);
                }
                if socket.is_none() {
                    self.connection_attempts += 1;
                    let mut ws = crate::exchange_network::websocket(url.as_str(), connect_timeout).map_err(|e| invalid(&e.to_string()))?;
                    match ws.get_mut() {
                        MaybeTlsStream::Plain(s) => {
                            s.set_read_timeout(Some(Duration::from_secs(5)))
                        }
                        MaybeTlsStream::Rustls(s) => {
                            s.sock.set_read_timeout(Some(Duration::from_secs(5)))
                        }
                        _ => return Err(invalid("unsupported WS transport")),
                    }
                    .map_err(|e| invalid(&e.to_string()))?;
                    let subscription = Json::object()
                        .set("type", Json::str("market"))
                        .set(
                            "assets_ids",
                            Json::array(match assets {Some(ids)=>ids.iter().map(|v|Json::str(v)).collect(),None=>vec![Json::str(&self.claim.asset_id)]}),
                        )
                        .set("custom_feature_enabled", Json::Bool(true));
                    ws.send(Message::Text(subscription.canonical_string().into()))
                        .map_err(|e| invalid(&e.to_string()))?;
                    *last_ping = Instant::now();
                    *socket = Some(Box::new(ws));
                }
                let ws = socket.as_mut().unwrap();
                // A half-open link can accept PING indefinitely. Incoming data or
                // a heartbeat must prove liveness within two heartbeat intervals.
                let mut inbound = Instant::now();
                loop {
                    if let Some(end) = self.capture_end {
                        let remaining = timeout(end);
                        if remaining.is_zero() {
                            return Ok(None);
                        }
                        match ws.get_mut() {
                            MaybeTlsStream::Plain(s) => s.set_read_timeout(Some(remaining)),
                            MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(Some(remaining)),
                            _ => return Err(invalid("unsupported WS transport")),
                        }
                        .map_err(|error| invalid(&error.to_string()))?;
                    }
                    if last_ping.elapsed() >= Duration::from_secs(8) {
                        ws.send(Message::Text("PING".into()))
                            .map_err(|e| invalid(&e.to_string()))?;
                        *last_ping = Instant::now();
                    }
                    if self.pair.as_ref().is_some_and(PairInput::done) {
                        return Ok(None);
                    }
                    if inbound.elapsed() >= Duration::from_secs(16) {
                        return Err(invalid("subscription lost heartbeat"));
                    }
                    let msg = ws.read();
                    let received = crate::jsonutil::now_ns();
                    if msg.is_ok() { inbound = Instant::now(); }
                    match msg {
                        Ok(Message::Text(s)) => {
                            return Ok(Some((s.to_string(), received, received)))
                        }
                        Ok(Message::Ping(v)) => {
                            ws.send(Message::Pong(v))
                                .map_err(|e| invalid(&e.to_string()))?;
                        }
                        Ok(Message::Pong(_)) => {}
                        Err(tungstenite::Error::Io(e))
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Ok(Message::Binary(_)) => {
                            return Err(EconError::Unsupported("unexpected binary WS message"))
                        }
                        Ok(Message::Frame(_)) => {}
                        other => {
                            return Err(invalid(&format!("socket closed: {other:?}")));
                        }
                    }
                }
            }
        }
    }
}

fn level(row: &Json, allow_zero: bool) -> Result<Level> {
    let price = Price::parse(row.str_field("price")?)?;
    let qty = Qty::parse(row.str_field("size")?)?;
    if price.is_negative()
        || price > Price::parse("1")?
        || (!allow_zero && !qty.is_positive())
    {
        return Err(invalid("level outside prediction-market bounds"));
    }
    Ok(Level { price, qty })
}

impl MarketDataAdapter for Feed {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }
    fn discover(&self) -> Vec<SourceBinding> {
        self.bindings.clone()
    }
    fn snapshot(&mut self, _: &SourceBinding) -> Result<NormalizedMarketEvent> {
        Err(EconError::Unsupported(
            "Polymarket waits for an observed source snapshot",
        ))
    }
    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(event));
            }
            let input = match self.pair.as_ref() {
                Some(link) if link.done() => return Ok(None),
                None | Some(PairInput { link: PairLink::Single, .. }) => self.next_input(None)?,
                Some(PairInput { link: PairLink::Mirror(rx), .. }) => rx.recv().ok(),
                Some(PairInput { link: PairLink::Socket(ids, tx), .. }) => {
                    let (ids,tx) = (ids.clone(),tx.clone());
                    let frame = self.next_input(Some(&ids))?;
                    if let Some(item) = &frame {
                        tx.try_send(item.clone()).map_err(|_| invalid("paired Reader unavailable or full"))?;
                    }
                    frame
                }
            };
            let Some((text, received, available)) = input else {
                return Ok(None);
            };
            if text.is_empty() {
                continue;
            }
            self.archive(&text,received)?;
            if text == "PONG" {
                continue;
            }
            let doc = Json::parse(&text)?;
            let avail = if matches!(self.source, Source::Socket { .. }) {
                crate::jsonutil::now_ns()
            } else {
                available
            };
            self.ingest_doc(&doc,received,avail)?;
        }
    }
}

impl Feed {
    fn archive(&mut self,text:&str,received:i64)->Result<()> {
            let Some(raw) = &self.raw else { return Ok(()) };
            raw.append(
                &Json::object()
                    .set("schema", Json::str("myrmeon-raw-wire/1"))
                    .set("protocol", Json::str("polymarket"))
                    .set("claim_sha256", Json::str(&self.claim_sha256))
                    .set("asset_id", Json::str(&self.claim.asset_id))
                    .set("source", Json::str(self.transport()))
                    .set("instrument", Json::str(self.claim.instrument.as_str()))
                    .set("generation", Json::int(self.generation as i64))
                    .set("received_at_ns", Json::int(received))
                    .set("text", Json::str(text))
                    .set("wire_sha256", Json::str(Digest::of(text.as_bytes()).hex())),
            )?;
        Ok(())
    }
    #[cfg(feature="interval")]
    pub(crate) fn rest_snapshot(&mut self, doc:&Json, recv:i64, available:i64)->Result<NormalizedMarketEvent>{
        self.pending.clear();
        self.decode(doc,recv,available)?;
        let mut e=self.pending.pop_front().ok_or_else(||invalid("missing REST outcome"))?;
        if !matches!(&e.payload,MarketPayload::Book{is_snapshot:true,..}) || !self.pending.is_empty(){
            return Err(invalid("invalid REST snapshot"))
        }
        e.provenance=format!("polymarket-rest:{}", self.claim.condition);
        Ok(e)
    }
    fn ingest_doc(&mut self,doc:&Json,recv:i64,avail:i64)->Result<()> {
            for row in doc
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(doc))
            {
            self.decode(row,recv,avail)?;
        }
        Ok(())
    }

    // One reader owns the socket. Each asset retains its own cursor, snapshot
    // requirement and archive. Drain a whole frame before advancing the clock.
    #[cfg(feature="interval")]
    #[cfg(test)]
    pub(crate) fn read_group(feeds:&mut [Self],assets:&[String])->Result<bool>{
        let Some(frame)=feeds.first_mut().ok_or_else(||invalid("empty subscription"))?.receive_frame(assets)? else{return Ok(false)};
        Self::process_frame(feeds,assets,frame)?;
        Ok(true)
    }
    #[cfg(feature="interval")]
    pub(crate) fn receive_frame(&mut self,assets:&[String])->Result<Option<(String,i64,i64)>>{
        self.next_input(Some(assets))
    }
    #[cfg(feature="interval")]
    pub(crate) fn process_frame(feeds:&mut [Self],assets:&[String],frame:(String,i64,i64))->Result<()>{
        if feeds.is_empty() || feeds.len()!=assets.len() || feeds.iter().zip(assets).any(|(f,id)| f.claim.asset_id!=*id || f.claim.condition!=feeds[0].claim.condition || !f.pending.is_empty()) {
            return Err(invalid("inconsistent outcome subscription"));
        }
        let (text,recv,available)=frame;
        if text.is_empty(){return Ok(())}
        for f in feeds.iter_mut(){ f.archive(&text,recv)?; }
        if text!="PONG" {
            let doc=Json::parse(&text)?;
            let at=if matches!(feeds[0].source,Source::Socket{..}){crate::jsonutil::now_ns()}else{available};
            for f in feeds {f.ingest_doc(&doc,recv,at)?;}
        }
        Ok(())
    }
    #[cfg(feature="interval")]
    pub(crate) fn drain_frame(&mut self)->impl Iterator<Item=NormalizedMarketEvent>+'_ { self.pending.drain(..) }
}

#[cfg(all(test, feature = "polymarket-native"))]
pub(super) fn tick_event(market: Json, tick: &str, timestamp: i64) -> NormalizedMarketEvent {
    let claim = market_outcomes(&market).unwrap().remove(0);
    let mut config = crate::reader::test_config(std::path::Path::new(""), "polymarket", claim.instrument.as_str());
    config.polymarket_market = Some(market);
    config.wire_public_ws = Some("ws://127.0.0.1:1".to_owned());
    let archive = RawArchive::spawn_with_sink(|_| Ok(())).unwrap();
    let mut feed = Feed::new(&config, &archive).unwrap();
    let row = Json::object()
        .set("event_type", Json::str("tick_size_change"))
        .set("market", Json::str(claim.condition))
        .set("asset_id", Json::str(claim.asset_id))
        .set("timestamp", Json::int(timestamp))
        .set("new_tick_size", Json::str(tick));
    feed.decode(&row, timestamp * 1_000_000, timestamp * 1_000_000).unwrap();
    let event = feed.pending.pop_front().unwrap();
    drop(feed);
    archive.finish();
    event
}

#[cfg(test)]
mod reconnect_tests {
    use super::*;
    use std::net::TcpListener;
    use std::path::Path;

    #[test]
    fn phase6_managed_single_and_pair_share_no_nested_retries() {
        for paired in [false, true] {
            let market = Json::object()
                .set("id", Json::str("109"))
                .set("conditionId", Json::str(format!("0x{:064x}", 512)))
                .set("version", Json::str("v2"))
                .set("outcomes", Json::str(r#"["Yes","No"]"#))
                .set("positionIds", Json::array(vec![Json::str("512"), Json::str("513")]));
            let asset = market_outcomes(&market).unwrap().remove(0);
            let mut config = crate::reader::test_config(Path::new(""), "polymarket", asset.instrument.as_str());
            config.polymarket_market = Some(market);
            config.max_reconnects = 3;
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            config.wire_public_ws = Some(format!("ws://{}", listener.local_addr().unwrap()));
            let server = std::thread::spawn(move || {
                let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
                let subscription = Json::parse(socket.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(subscription.get("assets_ids").unwrap().as_array().unwrap().len(),
                           if paired { 2 } else { 1 });
                socket.send(Message::Text("PONG".into())).unwrap();
                socket.close(None).unwrap();
            });
            let archive = RawArchive::spawn_with_sink(|_| Ok(())).unwrap();
            let mut feed = Feed::new(&config, &archive).unwrap();
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            drop(rx); // a failed mirror must retire the whole subscription
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            feed.pair = Some(PairInput {
                link: if paired { PairLink::Socket(["512".into(), "513".into()], tx) } else { PairLink::Single },
                refresh: Default::default(), generation: 0, cancel: cancel.clone(), end_ns: i64::MAX,
            });
            assert!(feed.next_event().is_err());
            assert_eq!(feed.connection_attempts, 1);
            cancel.store(true, std::sync::atomic::Ordering::Release);
            assert!(feed.next_event().unwrap().is_none());
            assert_eq!(feed.connection_attempts, 1);
            server.join().unwrap();
            drop(feed);
            archive.finish();
        }
    }

    #[test]
    fn connection_refused_then_rebuild_from_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let market = Json::object()
            .set("id", Json::str("109"))
            .set("conditionId", Json::str(format!("0x{:064x}", 512)))
            .set("version", Json::str("v2"))
            .set("outcomes", Json::str(r#"["Yes","No"]"#))
            .set("positionIds", Json::array(vec![Json::str("512"), Json::str("513")]));
        let asset = market_outcomes(&market).unwrap().remove(0);
        let mut config = crate::reader::test_config(Path::new(""), "polymarket", asset.instrument.as_str());
        config.polymarket_market = Some(market);
        config.wire_public_ws = Some(format!("ws://{address}"));
        config.max_reconnects = 1;
        config.capture_duration_ms = Some(15000);
        drop(listener);
        let archive = RawArchive::spawn_with_sink(|_| Ok(())).unwrap();
        let mut feed = Feed::new(&config, &archive).unwrap();
        let gap = feed.next_event().unwrap().unwrap();
        assert_eq!(gap.continuity.status, QualityStatus::Gap);
        assert_eq!(gap.source_generation, 2);
        let listener = TcpListener::bind(address).unwrap();
        let server = std::thread::spawn(move || {
            let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            assert!(socket.read().unwrap().to_text().unwrap().contains("512"));
            let message = |kind: &str| Json::object()
                .set("event_type", Json::str(kind))
                .set("timestamp", Json::str("1234"))
                .set("market", Json::str(&asset.condition))
                .set("asset_id", Json::str("512"));
            let level = Json::object().set("price", Json::str("0.2")).set("size", Json::str("4"));
            let change = level.clone().set("asset_id", Json::str("512")).set("side", Json::str("BUY"));
            for frame in [
                message("price_change").set("price_changes", Json::array(vec![change])),
                message("book").set("bids", Json::array(vec![level.clone()]))
                    .set("asks", Json::array(vec![level.set("price", Json::str("0.3"))])),
            ] {
                socket.send(Message::Text(frame.canonical_string().into())).unwrap();
            }
            socket.close(None).unwrap();
        });
        let delta = feed.next_event().unwrap().unwrap();
        assert_eq!(delta.continuity.reason, "POLYMARKET_BOOK_SNAPSHOT_REQUIRED");
        let snapshot = feed.next_event().unwrap().unwrap();
        assert!(matches!(snapshot.payload, MarketPayload::Book { is_snapshot: true, .. }));
        assert_eq!(snapshot.source_generation, 2);
        assert_eq!(feed.reconnect_attempt, 0);
        assert!(feed.next_event().is_err());
        server.join().unwrap();
        drop(feed);
        archive.finish();
    }
}
