//! Public reference channels. One bounded merger per physical market stream.
pub(crate) mod external;
use super::book_sources::{Mode, Policy};

fn depth_quote(text: &str, perp: bool, recv: i64) -> Result<Tick> {
    let doc = Json::parse(text)?;
    let id = doc.uint_field("lastUpdateId")?;
    let time = if perp {
        Some(
            doc.int_field("T")?
                .checked_mul(1_000_000)
                .filter(|v| *v > 0 && *v <= recv)
                .ok_or("USD-M depth clock")?,
        )
    } else {
        None
    };
    let bids = crate::market_adapter::levels_from_wire(doc.get("bids"))?;
    let asks = crate::market_adapter::levels_from_wire(doc.get("asks"))?;
    if id == 0
        || bids.windows(2).any(|r| r[0].price <= r[1].price)
        || asks.windows(2).any(|r| r[0].price >= r[1].price)
        || bids
            .iter()
            .chain(&asks)
            .any(|l| !l.price.is_positive() || !l.qty.is_positive())
    {
        return Err("invalid depth ladder".into());
    }
    let (bid, ask) = (bids.first().ok_or("no bid")?, asks.first().ok_or("no ask")?);
    quote(
        id,
        time,
        bid.price.raw(),
        ask.price.raw(),
        bid.qty.raw(),
        ask.qty.raw(),
    )
}

#[test]
fn snapshot_clock_and_depth() -> Result<()> {
    let data = r#"{"lastUpdateId":43,"T":2000,"bids":[["1","3"]],"asks":[["2","1"]]}"#;
    let cash = depth_quote(data, false, 3_000_000_000)?;
    assert_eq!(cash.time, None);
    assert_eq!(cash.values["MICROPRICE"], "1.75");
    assert_eq!(
        depth_quote(data, true, 3_000_000_000)?.time,
        Some(2_000_000_000)
    );
    assert!(depth_quote(data, true, 999).is_err());
    assert!(depth_quote(&data.replace("2\"", "1\""), false, 999).is_err());
    Ok(())
}

use super::{series::Msg, Result};
use crate::{
    exchange_network,
    jsonutil::now_ns,
    market_adapter::{decode_wire, WireMessage, WireProtocol},
};
use myrmeon_core::{
    json::Json,
    market::MarketPayload,
    strategy::interval::{rollover::Calendar, Event},
    Price,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    path::PathBuf,
    sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender},
    thread,
    time::{Duration, Instant},
};
use tungstenite::{stream::MaybeTlsStream, Message};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tick {
    id: u64,
    time: Option<i64>,
    values: BTreeMap<String, String>,
    facts: String,
}
fn quote(id: u64, time: Option<i64>, b: i64, a: i64, bq: u64, aq: u64) -> Result<Tick> {
    if b <= 0 || a <= b || bq == 0 || aq == 0 {
        return Err("invalid two-sided quote".into());
    }
    let mid = (i128::from(a) + i128::from(b)) / 2;
    let micro = (i128::from(a) * i128::from(bq) + i128::from(b) * i128::from(aq))
        / (i128::from(bq) + i128::from(aq));
    let values = [
        ("BID", b),
        ("ASK", a),
        ("MID", mid.try_into()?),
        ("MICROPRICE", micro.try_into()?),
    ]
    .into_iter()
    .map(|(k, p)| (k.to_owned(), Price::from_raw(p).to_canonical()))
    .collect();
    Ok(Tick {
        id,
        time,
        values,
        facts: format!("{b}:{a}:{bq}:{aq}"),
    })
}
fn parse(
    text: &str,
    symbol: &str,
    perp: bool,
    bbo: bool,
    mark_stream: bool,
    recv: i64,
) -> Result<Tick> {
    let data = Json::parse(text)?;
    let row = data.get("data").unwrap_or(&data);
    if row.str_field("s")? != symbol {
        return Err("reference symbol mismatch".into());
    }
    let rows = decode_wire(
        if perp {
            WireProtocol::BinanceUsdMPerp
        } else {
            WireProtocol::BinanceSpot
        },
        &data,
        recv,
    )?;
    match rows.as_slice() {
        [WireMessage::MarkPrice {
            mark,
            index,
            occurred_ns: Some(time),
            ..
        }] if perp && mark_stream && *time > 0 && mark.is_positive() => {
            let mut values = BTreeMap::from([("MARK".into(), mark.to_canonical())]);
            if let Some(index) = index.filter(|p| p.is_positive()) {
                values.insert("INDEX".into(), index.to_canonical());
            }
            Ok(Tick {
                id: (*time).try_into()?,
                time: Some(*time),
                facts: format!("{mark:?}:{index:?}"),
                values,
            })
        }
        [WireMessage::Quote {
            update_id,
            bid: Some(b),
            ask: Some(a),
            bid_qty: Some(bq),
            ask_qty: Some(aq),
            occurred_ns,
        }] if bbo => {
            if perp && occurred_ns.is_none() {
                return Err("missing quote event time".into());
            }
            quote(
                *update_id,
                *occurred_ns,
                b.raw(),
                a.raw(),
                bq.raw(),
                aq.raw(),
            )
        }
        [WireMessage::Trade {
            native_id,
            payload,
            occurred_ns: Some(t),
        }] if !bbo && !mark_stream => {
            let price = match payload {
                MarketPayload::IndividualTrade {
                    price,
                    qty,
                    side: Some(_),
                } if !perp && qty.is_positive() => price,
                MarketPayload::AggregateTrade {
                    price,
                    qty,
                    side: Some(_),
                    ..
                } if perp && qty.is_positive() => price,
                _ => return Err("invalid trade type or amount".into()),
            };
            if !price.is_positive() {
                return Err("invalid trade price".into());
            }
            Ok(Tick {
                id: native_id.parse()?,
                time: Some(*t),
                values: BTreeMap::from([("LAST".into(), price.to_canonical())]),
                facts: format!("{payload:?}"),
            })
        }
        _ => Err("reference wire type mismatch".into()),
    }
}
#[derive(Default)]
struct Merge {
    last: Option<u64>,
    seen: BTreeMap<u64, Tick>,
    pending: BTreeMap<u64, (Tick, i64)>,
    since: Option<Instant>,
}
impl Merge {
    fn accept(&mut self, t: Tick, recv: i64, continuous: bool) -> Result<Vec<(Tick, i64)>> {
        let id = t.id;
        if let Some(old) = self
            .seen
            .get(&id)
            .or_else(|| self.pending.get(&id).map(|p| &p.0))
        {
            if old != &t {
                return Err("conflicting native identity".into());
            }
            return Ok(vec![]);
        }
        if self.last.is_some_and(|x| id <= x) {
            return Ok(vec![]);
        }
        if continuous && self.last.is_some_and(|x| id - x > 1) {
            self.pending.insert(id, (t, recv));
            self.since.get_or_insert_with(Instant::now);
            return Ok(vec![]);
        }
        let mut out = vec![(t, recv)];
        while let Some((last, _)) = out.last() {
            self.last = Some(last.id);
            self.seen.insert(last.id, last.clone());
            if self.seen.len() > 4096 {
                self.seen.pop_first();
            }
            let Some(next) = last.id.checked_add(1).and_then(|k| self.pending.remove(&k)) else {
                break;
            };
            out.push(next);
        }
        if self.pending.is_empty() {
            self.since = None
        }
        Ok(out)
    }
    fn full(&self) -> bool {
        self.pending.len() >= 256
    }
    fn drain_gap(&mut self) -> Vec<(Tick, i64)> {
        self.since = None;
        self.last = self.pending.last_key_value().map(|(&k, _)| k).or(self.last);
        let rows = std::mem::take(&mut self.pending);
        for (&id, (t, _)) in &rows {
            self.seen.insert(id, t.clone());
        }
        while self.seen.len() > 4096 {
            self.seen.pop_first();
        }
        // One gap notification starts one new continuous suffix. Earlier islands
        // remain in the raw evidence only, never in the rebuilt indicator history.
        let mut suffix = Vec::new();
        for (id, row) in rows.into_iter().rev() {
            if id.checked_add(suffix.len() as u64) != self.last {
                break;
            }
            suffix.push(row);
        }
        suffix.reverse();
        suffix
    }
}
type Wire = (usize, i64, std::result::Result<String, String>);
fn producer(route: usize, url: String, end: i64, tx: SyncSender<Wire>) {
    while now_ns() < end {
        let result = (|| -> Result<()> {
            let mut ws = exchange_network::websocket(&url, Duration::from_secs(6))?;
            match ws.get_mut() {
                MaybeTlsStream::Rustls(s) => {
                    s.sock.set_read_timeout(Some(Duration::from_secs(5)))?
                }
                _ => return Err("TLS required".into()),
            }
            while now_ns() < end {
                let text = match ws.read()? {
                    Message::Text(t) => t,
                    Message::Ping(_) => {
                        ws.flush()?;
                        continue;
                    }
                    Message::Pong(_) => continue,
                    _ => return Err("reference closed".into()),
                };
                if tx.send((route, now_ns(), Ok(text.to_string()))).is_err() {
                    return Ok(());
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => break,
            Err(e) => {
                if tx.send((route, now_ns(), Err(e.to_string()))).is_err() {
                    break;
                }
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Optional compression on the existing archive writers. Always finish
/// the stream explicitly so final frame and checksum failures propagate.
pub(super) enum ReferenceLog {
    Plain(std::io::BufWriter<std::fs::File>),
    Compressed(zstd::Encoder<'static, std::io::BufWriter<std::fs::File>>),
}
impl ReferenceLog {
    pub(super) fn create(mut path: PathBuf, compressed: bool) -> std::io::Result<Self> {
        if compressed {
            path.set_extension("jsonl.zst");
        }
        let file = std::io::BufWriter::new(std::fs::File::create_new(path)?);
        if !compressed {
            return Ok(Self::Plain(file));
        }
        let mut enc = zstd::Encoder::new(file, 1)?;
        enc.include_checksum(true)?;
        Ok(Self::Compressed(enc))
    }
    pub(super) fn finish(self) -> std::io::Result<()> {
        let mut file = match self {
            Self::Plain(f) => f,
            Self::Compressed(enc) => enc.finish()?,
        };
        file.flush()?;
        file.get_ref().sync_data()
    }
}
impl std::io::Write for ReferenceLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(f) => f.write(bytes),
            Self::Compressed(enc) => enc.write(bytes),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(f) => f.flush(),
            Self::Compressed(enc) => enc.flush(),
        }
    }
}

pub(super) fn subscribe(
    calendar: &Calendar,
    spec: &Value,
    end: i64,
    root: PathBuf,
    tx: SyncSender<Msg>,
) -> Result<Vec<thread::JoinHandle<()>>> {
    let mut groups = BTreeMap::<(bool, String, bool, bool), Vec<(String, String)>>::new();
    let mut other = BTreeMap::<(String, String, bool), Vec<(String, String)>>::new();
    let dual = match spec.get("spot_routes").and_then(Value::as_str) {
        None if spec.get("spot_routes").is_none() => false,
        Some("primary") => false,
        Some("first_arrival") => true,
        _ => return Err("spot_routes".into()),
    };
    for alias in calendar.references.keys() {
        let src = &calendar.template.sources[alias];
        let parts = src.binding.split('/').collect::<Vec<_>>();
        let external = match parts.as_slice() {
            [v @ ("okx-spot" | "bybit-spot"), "SPOT", s, "TRADE"] => Some((*v, *s, false, "LAST")),
            [v @ ("okx-spot" | "bybit-spot"), "SPOT", s, "QUOTE", f]
            | [v @ ("okx-swap" | "bybit-linear"), "PERP", s, "QUOTE", f] => {
                Some((*v, *s, true, *f))
            }
            _ => None,
        };
        if let Some((venue, symbol, book, field)) = external {
            external::topic(venue, symbol, book)?;
            if book && !matches!(field, "MID" | "MICROPRICE" | "ASK" | "BID") {
                return Err("quote field".into());
            }
            other
                .entry((venue.into(), symbol.into(), book))
                .or_default()
                .push((alias.clone(), field.into()));
            continue;
        }
        let (perp, symbol, bbo, field) = match parts.as_slice() {
            ["binance-spot", "SPOT", s, "INDIVIDUAL_TRADE"] => (false, *s, false, "LAST"),
            ["binance-usdm", "PERP", s, field @ ("MARK" | "INDEX")] => (true, *s, false, *field),
            ["binance-usdm", "PERP", s, "TRADE"] => (true, *s, false, "LAST"),
            ["binance-spot", "SPOT", s, "QUOTE_LOCAL", f] if src.axis == "available" => {
                (false, *s, true, *f)
            }
            ["binance-usdm", "PERP", s, "QUOTE", f] => (true, *s, true, *f),
            _ => return Err(format!("unsupported public binding {alias}").into()),
        };
        if symbol.is_empty()
            || symbol.len() > 40
            || !symbol
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            || bbo && !matches!(field, "MID" | "BID" | "ASK" | "MICROPRICE")
        {
            return Err("invalid reference symbol or field".into());
        }
        groups
            .entry((perp, symbol.into(), bbo, matches!(field, "MARK" | "INDEX")))
            .or_default()
            .push((alias.clone(), field.into()));
    }
    for (venue, perp) in [("binance-spot", false), ("binance-usdm", true)] {
        if Policy::parse(spec, venue)?.mode != Mode::Stream
            && !groups.keys().any(|(p, _, b, _)| *p == perp && *b)
        {
            return Err(format!("book_sources.{venue} requires a quote binding").into());
        }
    }
    let mut handles = vec![];
    for ((venue, symbol, bbo), fields) in other {
        handles.push(external::subscribe(
            venue,
            symbol,
            bbo,
            fields,
            end,
            spec["book_archive"] == "jsonl.zst",
            root.clone(),
            tx.clone(),
        )?);
    }
    for ((perp, symbol, bbo, mark_stream), fields) in groups {
        let channel = if mark_stream {
            "markPrice@1s"
        } else if bbo {
            "bookTicker"
        } else if perp {
            "aggTrade"
        } else {
            "trade"
        };
        let stream = format!("{}@{channel}", symbol.to_ascii_lowercase());
        let mut urls = vec![if perp {
            format!(
                "wss://fstream.binance.com/{}/stream?streams={stream}",
                if bbo { "public" } else { "market" }
            )
        } else {
            format!("wss://stream.binance.com:443/ws/{stream}")
        }];
        if dual && !perp && !bbo {
            urls.push(format!("wss://data-stream.binance.vision/ws/{stream}"))
        }
        let mut file = ReferenceLog::create(
            root.join(format!(
                "ref-{}-{stream}-{}.jsonl",
                if perp { "perp" } else { "spot" },
                now_ns()
            )),
            spec["book_archive"] == "jsonl.zst",
        )?;
        let tx = tx.clone();
        let (sender, rx) = sync_channel::<Wire>(4096);
        let policy = Policy::parse(spec, if perp { "binance-usdm" } else { "binance-spot" })?;
        let snapshots = bbo && policy.mode != Mode::Stream;
        let mut online = vec![false; if snapshots { 2 } else { urls.len() }];
        if snapshots {
            use crate::market_adapter::BinancePublicEndpoints as Endpoints;
            let ep = if perp {
                Endpoints::usdm_perp(&symbol)?
            } else {
                Endpoints::spot(&symbol)?
            };
            let url = ep.depth_url(5);
            let client = policy.client()?;
            if policy.mode == Mode::Snapshot {
                urls.clear();
            }
            let sender = sender.clone();
            handles.push(thread::spawn(move || {
                policy.poll(client, &url, None, end, |_, received, row| {
                    sender.send((1, received, row)).is_ok()
                })
            }));
        }
        for (route, url) in urls.into_iter().enumerate() {
            let sender = sender.clone();
            handles.push(thread::spawn(move || producer(route, url, end, sender)));
        }
        drop(sender);
        handles.push(thread::spawn(move||{
       let gap=|reason:String|tx.send(Msg::ReferenceGap(fields.iter().map(|p|p.0.clone()).collect(),reason)).is_ok();
       let mut merge=Merge::default();
       let mut selected_route=None;
       loop{
          let rows=if merge.full()||merge.since.is_some_and(|t|t.elapsed()>=Duration::from_millis(50)){
             if !gap("trade id gap".into()){break}
             merge.drain_gap()
          }else{
             let (route,recv,raw)=match rx.recv_timeout(Duration::from_millis(10)){
                Ok(v)=>v,Err(RecvTimeoutError::Timeout)=>continue,Err(_)=>break
             };
             let raw=match raw{Ok(s)=>s,Err(reason)=>{
                online[route]=false;
                if !online.contains(&true)&&!gap(reason.clone()){break}
                if tx.send(Msg::Note(json!({"type":"route_down","symbol":symbol,"route":route,"reason":reason,"at":recv}))).is_err(){break}
                continue
             }};
             writeln!(file,"{}",json!({"route":route,"received_at_ns":recv,"wire":raw})).expect("reference archive write");
             let snapshot=snapshots && route==1;
             let decoded=if snapshot {depth_quote(&raw,perp,recv)}else{parse(&raw,&symbol,perp,bbo,mark_stream,recv)};
             let t=match decoded {Ok(t)=>t,Err(e)=>{
                 online[route]=false;
                 if !online.contains(&true) && !gap(e.to_string()){break}
                 if tx.send(Msg::Note(json!({"type":"route_down","symbol":symbol,"route":route,"reason":e.to_string(),"at":recv}))).is_err(){break}
                 continue
             }};
             if snapshots {
                 // Depth and bookTicker share update IDs, not necessarily identical send timestamps.
                 if let Some(prev)=merge.seen.get(&t.id) {
                     if prev.facts!=t.facts {gap("conflicting BBO identity".into());file.finish().expect("archive finish");panic!("conflicting BBO identity")}
                     continue
                 }
                 if merge.last.is_some_and(|id|id>=t.id){continue}
                 if selected_route!=Some(route){
                     selected_route=Some(route);
                     if tx.send(Msg::Note(json!({"type":"book_route","symbol":symbol,"venue":if perp{"binance-usdm"}else{"binance-spot"},"source":if snapshot{"REST"}else{"WS"},"update_id":t.id,"at":recv}))).is_err(){break}
                 }
             }
             online[route]=true;
             match merge.accept(t,recv,!bbo && !mark_stream){
                Ok(o)=>o,Err(e)=>{gap(e.to_string());file.finish().expect("archive finish");panic!("conflicting public reference identity")}
             }
          };
          for (tick,recv) in rows{
             let events=fields.iter().map(|(alias,field)|Event{source:alias.clone(),seq:tick.id,id:if snapshots{format!("{symbol}:{}:{}",if selected_route==Some(1){"REST"}else{"WS"},tick.id)}else{format!("{symbol}:{}",tick.id)},occurred_at_ns:tick.time.unwrap_or(recv),received_at_ns:recv,available_at_ns:None,value:tick.values.get(field).cloned(),fault:(!tick.values.contains_key(field)).then_some(myrmeon_core::strategy::interval::Fault::Missing)}).collect();
             if tx.send(Msg::Reference(events)).is_err(){file.finish().expect("archive finish");return}
          }
       }
       file.finish().expect("reference archive finish");
    }));
    }
    Ok(handles)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_arrival_preserves_order_and_detects_conflicts() -> Result<()> {
        let mut m = Merge::default();
        let tick = |n| quote(n, None, 100, 110, 3, 1).unwrap();
        assert_eq!(m.accept(tick(7), 10, true)?.len(), 1);
        assert!(m.accept(tick(9), 11, true)?.is_empty());
        assert!(m.accept(tick(9), 12, true)?.is_empty());
        let a = m.accept(tick(8), 13, true)?;
        assert_eq!(
            a.iter().map(|(t, r)| (t.id, *r)).collect::<Vec<_>>(),
            [(8, 13), (9, 11)]
        );
        assert!(m.accept(tick(7), 15, true)?.is_empty());
        assert!(m.accept(quote(7, None, 101, 110, 3, 1)?, 16, true).is_err());
        assert!(m.accept(tick(12), 17, true)?.is_empty());
        assert!(m.accept(tick(14), 18, true)?.is_empty());
        assert!(m.accept(tick(15), 19, true)?.is_empty());
        assert_eq!(
            m.drain_gap()
                .into_iter()
                .map(|(t, _)| t.id)
                .collect::<Vec<_>>(),
            [14, 15]
        );
        assert_eq!(m.accept(tick(20), 18, false)?.len(), 1);
        Ok(())
    }
    #[test]
    fn burst_recovers_after_capacity_gap() -> Result<()> {
        let mut merge = Merge::default();
        for id in std::iter::once(1).chain(3..=258) {
            merge.accept(quote(id, None, 10, 11, 1, 1)?, 1, true)?;
        }
        assert!(merge.full());
        assert_eq!(merge.drain_gap().len(), 256);
        assert_eq!(
            merge
                .accept(quote(259, None, 10, 11, 1, 1)?, 2, true)?
                .len(),
            1
        );
        Ok(())
    }
    #[test]
    fn mark_and_index_use_event_time_without_substitution() -> Result<()> {
        let row = r#"{"e":"markPriceUpdate","s":"XY","p":"105","i":"102","E":1500}"#;
        let t = parse(row, "XY", true, false, true, 2_000_000_000)?;
        assert_eq!(t.time, Some(1_500_000_000));
        assert_eq!(t.values["MARK"], "105");
        assert_eq!(t.values["INDEX"], "102");
        assert!(parse(row, "XY", true, false, false, 2_000_000_000).is_err());
        let one = r#"{"e":"markPriceUpdate","s":"XY","p":"105","E":1500}"#;
        let t = parse(one, "XY", true, false, true, 2_000_000_000)?;
        assert!(!t.values.contains_key("INDEX"));
        Ok(())
    }
    #[test]
    fn quote_clocks_and_prices() -> Result<()> {
        let row = r#"{"s":"XY","u":15,"b":"100","a":"104","B":"3","A":"1"}"#;
        let t = parse(row, "XY", false, true, false, 55)?;
        assert_eq!(t.time, None);
        assert_eq!(t.values["MID"], "102");
        assert_eq!(t.values["MICROPRICE"], "103");
        assert!(parse(row, "XY", true, true, false, 55).is_err());
        assert!(quote(1, None, 10, 9, 1, 1).is_err());
        assert!(quote(1, None, 10, 11, 0, 1).is_err());
        Ok(())
    }
}
