//! Public snapshots/trades only. Local ordinals order delivered observations,
//! never attest to upstream completeness.
use super::{
    exchange_network, json, now_ns, quote, thread, Duration, Event, MaybeTlsStream, Message, Msg,
    PathBuf, Price, Result, SyncSender, Tick, Value, Write,
};
use myrmeon_core::Qty;
use std::collections::{BTreeMap, VecDeque};

pub(crate) fn topic(venue: &str, symbol: &str, book: bool) -> Result<(String, String, String)> {
    let okx = venue.starts_with("okx");
    if symbol.is_empty()
        || symbol.len() > 48
        || !symbol
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || okx && b == b'-')
        || okx && (symbol.ends_with("-SWAP") != (venue == "okx-swap"))
    {
        return Err("invalid public instrument".into());
    }
    if okx {
        let ch = if book { "bbo-tbt" } else { "trades" };
        return Ok((
            "wss://ws.okx.com:443/ws/v5/public".into(),
            json!({"op":"subscribe","args":[{"channel":ch,"instId":symbol}]}).to_string(),
            ch.into(),
        ));
    }
    let ch = format!(
        "{}.{symbol}",
        if book { "orderbook.1" } else { "publicTrade" }
    );
    let market = if venue == "bybit-linear" {
        "linear"
    } else {
        "spot"
    };
    Ok((
        format!("wss://stream.bybit.com/v5/public/{market}"),
        json!({"op":"subscribe","args":[ch]}).to_string(),
        ch,
    ))
}
/// Decode an observed public reference tick without the series runner,
/// its strategy calendar or its always-on wire archive.
pub(crate) fn observations(
    text: &str, symbol: &str, channel: &str, okx: bool, quote: bool,
) -> Result<Vec<(String, u64, String, Value)>> {
    Ok(parse(text, symbol, channel, okx, quote)?.into_iter().map(|(key, tick)| {
        (key, tick.id, tick.facts, json!({"occurred_at_ns":tick.time,"payload":tick.values}))
    }).collect())
}

fn ns(value: &Value) -> Result<i64> {
    let v = if let Some(s) = value.as_str() {
        s.parse()?
    } else {
        value.as_i64().ok_or("missing timestamp")?
    };
    Ok(v.checked_mul(1_000_000)
        .filter(|n| *n > 0)
        .ok_or("bad timestamp")?)
}
fn parse(
    text: &str,
    symbol: &str,
    topic: &str,
    ok: bool,
    book: bool,
) -> Result<Vec<(String, Tick)>> {
    let j: Value = serde_json::from_str(text)?;
    if j["event"] == "error" || j["success"] == false {
        return Err("public subscription rejected".into());
    }
    if j["event"] == "subscribe" || j["success"] == true {
        return Ok(vec![]);
    }
    if (ok && (j["arg"]["instId"] != symbol || j["arg"]["channel"] != topic))
        || (!ok && j["topic"] != topic)
    {
        return Err("wrong channel".into());
    }
    if book {
        if (ok
            && (topic != "bbo-tbt"
                || j.get("action").is_some_and(|a| a != "snapshot")
                || j["data"].as_array().is_none_or(|rows| rows.len() != 1)))
            || (!ok && j["type"] != "snapshot")
        {
            return Err("complete snapshot required".into());
        }
        let (b, a, time, id) = if ok {
            let d = &j["data"][0];
            (
                &d["bids"][0],
                &d["asks"][0],
                ns(&d["ts"])?,
                d["seqId"].as_u64().ok_or("missing seq")?,
            )
        } else {
            let d = &j["data"];
            if d["s"] != symbol {
                return Err("wrong symbol".into());
            }
            (
                &d["b"][0],
                &d["a"][0],
                ns(&j["ts"])?,
                d["u"].as_u64().ok_or("update id")?,
            )
        };
        let level = |v: &Value| -> Result<(i64, u64)> {
            Ok((
                Price::parse(v[0].as_str().ok_or("price")?)?.raw(),
                Qty::parse(v[1].as_str().ok_or("size")?)?.raw(),
            ))
        };
        let (b, bq) = level(b)?;
        let (a, aq) = level(a)?;
        return Ok(vec![(id.to_string(), quote(id, Some(time), b, a, bq, aq)?)]);
    }
    let mut rows = vec![];
    for t in j["data"].as_array().ok_or("public trades")? {
        let (sym, id, price, qty, tm, side) = if ok {
            ("instId", "tradeId", "px", "sz", "ts", "side")
        } else {
            ("s", "i", "p", "v", "T", "S")
        };
        if t[sym] != symbol {
            return Err("wrong trade symbol".into());
        }
        let at = ns(&t[tm])?;
        let p = Price::parse(t[price].as_str().ok_or("price")?)?;
        let size = Qty::parse(t[qty].as_str().ok_or("quantity")?)?;
        if !size.is_positive() || !p.is_positive() {
            return Err("trade terms".into());
        }
        let key = t[id]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("trade identity")?;
        rows.push((
            key.to_owned(),
            Tick {
                id: 0,
                time: Some(at),
                values: BTreeMap::from([("LAST".into(), p.to_canonical())]),
                facts: format!("{p}:{size}:{at}:{}", t[side]),
            },
        ));
    }
    Ok(rows)
}
pub(super) fn subscribe(
    venue: String,
    symbol: String,
    book: bool,
    fields: Vec<(String, String)>,
    end: i64,
    compressed:bool,
    root: PathBuf,
    tx: SyncSender<Msg>,
) -> Result<thread::JoinHandle<()>> {
    let (url, sub, topic) = topic(&venue, &symbol, book)?;
    let ok = venue.starts_with("okx");
    let mut file = super::ReferenceLog::create(
        root.join(format!("ref-{venue}-{symbol}-{topic}-{}.jsonl", now_ns())),
    compressed)?;
    Ok(thread::spawn(move || {
        let mut seq = 0;
        let mut recent = BTreeMap::new();
        let mut keys = VecDeque::new();
        while now_ns() < end {
            let result = (|| -> Result<()> {
                let mut ws = exchange_network::websocket(&url, Duration::from_secs(6))?;
                match ws.get_mut() {
                    MaybeTlsStream::Rustls(s) => {
                        s.sock.set_read_timeout(Some(Duration::from_secs(8)))?
                    }
                    _ => return Err("TLS required".into()),
                }
                ws.send(Message::Text(sub.clone().into()))?;
                let mut previous: Option<Tick> = None;
                let mut ping = std::time::Instant::now();
                while now_ns() < end {
                    if ping.elapsed() >= Duration::from_secs(15) {
                        ws.send(Message::Text(if ok {
                            "ping".into()
                        } else {
                            r#"{"op":"ping"}"#.into()
                        }))?;
                        ping = std::time::Instant::now();
                    }
                    let text = match ws.read()? {
                        Message::Text(t) => t,
                        Message::Ping(_) => {
                            ws.flush()?;
                            continue;
                        }
                        Message::Pong(_) => continue,
                        _ => return Err("reference closed".into()),
                    };
                    let recv = now_ns();
                    if text.as_str() == "pong" {
                        continue;
                    }
                    writeln!(
                        file,
                        "{}",
                        json!({"received_at_ns":recv,"wire":text.as_str()})
                    )
                    .expect("public archive write");
                    for (key, t) in parse(&text, &symbol, &topic, ok, book)? {
                        if book {
                            if let Some(last) = &previous {
                                if last.id == t.id && last.facts == t.facts {
                                    continue;
                                }
                                if t.id <= last.id {
                                    return Err("quote sequence reset".into());
                                }
                            }
                            previous = Some(t.clone());
                        } else {
                            if let Some(f) = recent.get(&key) {
                                if f != &t.facts {
                                    return Err("conflicting trade".into());
                                }
                                continue;
                            }
                            recent.insert(key.clone(), t.facts.clone());
                            keys.push_back(key.clone());
                            if keys.len() > 4096 {
                                recent.remove(&keys.pop_front().unwrap());
                            }
                        }
                        seq += 1;
                        let events = fields
                            .iter()
                            .map(|(alias, field)| Event {
                                source: alias.clone(),
                                seq,
                                id: format!("{venue}:{symbol}:{key}"),
                                occurred_at_ns: t.time.unwrap(),
                                received_at_ns: recv,
                                available_at_ns: None,
                                value: Some(t.values[field].clone()),
                                fault: None,
                            })
                            .collect();
                        tx.send(Msg::Reference(events)).map_err(|_| "end")?;
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                if tx
                    .send(Msg::ReferenceGap(
                        fields.iter().map(|p| p.0.clone()).collect(),
                        e.to_string(),
                    ))
                    .is_err()
                {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
        file.finish().expect("public archive finish");
    }))
}
#[test]
fn public_snapshots_are_bound() -> Result<()> {
    let ok = r#"{"arg":{"instId":"A-B","channel":"bbo-tbt"},"action":"snapshot","data":[{"ts":"100","seqId":7,"asks":[["12","3"]],"bids":[["10","1"]]}]}"#;
    assert_eq!(
        parse(ok, "A-B", "bbo-tbt", true, true)?[0].1.values["MICROPRICE"],
        "10.5"
    );
    assert!(parse(ok, "X-B", "bbo-tbt", true, true).is_err());
    let no_action = ok.replace(r#""action":"snapshot","#, "");
    assert_eq!(parse(&no_action, "A-B", "bbo-tbt", true, true)?.len(), 1);
    assert!(parse(
        &ok.replace("snapshot", "update"),
        "A-B",
        "bbo-tbt",
        true,
        true
    )
    .is_err());
    let by = r#"{"topic":"orderbook.1.XY","type":"snapshot","ts":150,"data":{"s":"XY","u":1,"b":[["10","1"]],"a":[["11","1"]]}}"#;
    assert_eq!(
        parse(by, "XY", "orderbook.1.XY", false, true)?[0].1.time,
        Some(150000000)
    );
    assert!(parse(
        &by.replace("snapshot", "delta"),
        "XY",
        "orderbook.1.XY",
        false,
        true
    )
    .is_err());
    Ok(())
}
