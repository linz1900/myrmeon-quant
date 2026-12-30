//! Inspect a pinned research table without interpreting a row as executable depth.
//! The caller still has to apply its own as-of cut to the visibility clock.
use myrmeon_core::{Digest, EconError, Json, Price, Result};
use std::{collections::BTreeSet, io::Read};

mod feed;
pub use feed::observe;

const MAX_BYTES: usize = 8 << 20;
const IDENTITY: &[&str] = &["provider", "source", "symbol", "venue", "listing"];
const QUOTE: &[&str] = &["bid_price", "bid_size", "ask_price", "ask_size"];
const MODELED: &str = "MODELED_VISIBILITY";

fn invalid(reason: &str) -> EconError {
    EconError::InvalidInput(format!("local market table: {reason}"))
}

fn require(condition: bool, reason: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(reason))
    }
}

// Debug escaping also quotes combining accents. Preserve ordinary decomposed
// names without accepting invisible controls, separators or bidi overrides.
fn printable(value: &str) -> bool {
    value.chars().all(|ch| {
        matches!(ch, ' '..='~' | '\u{0300}'..='\u{034e}' | '\u{0350}'..='\u{036f}')
            || ch.escape_debug().eq(std::iter::once(ch))
    })
}

fn text<'a>(row: &'a Json, key: &str) -> Result<&'a str> {
    let value = row.str_field(key)?;
    require(
        (1..=128).contains(&value.len()) && value.trim() == value && printable(value),
        "invalid identity",
    )?;
    Ok(value)
}

fn code(units: &Json, key: &str) -> Result<()> {
    let value = units.str_field(key)?;
    require(
        (1..=16).contains(&value.len())
            && value.as_bytes()[0].is_ascii_uppercase()
            && value
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && value != "UNKNOWN",
        "missing or invalid unit",
    )
}

// Use the core's exact signed scale and reject alternate spellings on this wire.
fn decimal(row: &Json, key: &str, minimum: i64) -> Result<i64> {
    let value = row.str_field(key)?;
    require(value.len() <= 21, "decimal too long")?;
    let number = Price::parse(value)?;
    require(
        number.to_canonical() == value && number.raw() >= minimum,
        "decimal range or precision",
    )?;
    Ok(number.raw())
}

fn quote(level: &Json) -> Result<(i64, i64)> {
    let bid = decimal(level, "bid_price", 1)?;
    let ask = decimal(level, "ask_price", 1)?;
    decimal(level, "bid_size", 1)?;
    decimal(level, "ask_size", 1)?;
    require(bid < ask, "locked or crossed quote")?;
    Ok((bid, ask))
}

fn snapshot(row: &Json) -> Result<()> {
    let levels = row
        .config_array("levels")?
        .ok_or_else(|| invalid("missing levels"))?;
    require((1..=20).contains(&levels.len()), "book depth")?;
    let mut previous = None;
    for level in levels {
        level.config_fields("book level", QUOTE)?;
        let (bid, ask) = quote(level)?;
        if let Some((higher, lower)) = previous {
            require(bid < higher && ask > lower, "unordered book")?;
        }
        previous = Some((bid, ask));
    }
    Ok(())
}

fn bar(row: &Json, units: &Json, quality: &mut Vec<&'static str>) -> Result<()> {
    let open = decimal(row, "open", 1)?;
    let close = decimal(row, "close", 1)?;
    if row.get("high").is_none() && row.get("low").is_none() {
        quality.push("PARTIAL_OHLC");
    } else {
        require(
            decimal(row, "high", 1)? >= open.max(close)
                && decimal(row, "low", 1)? <= open.min(close),
            "bar price bounds",
        )?;
    }
    if row.get("volume").is_some() {
        decimal(row, "volume", 0)?;
        match units.str_field("volume")? {
            "SHARES" | "BASE" | "QUOTE" | "CONTRACTS" => {}
            // Keep the raw observation. It has no known conversion to size or turnover.
            "UNKNOWN" => quality.push("UNKNOWN_VOLUME_UNIT"),
            _ => return Err(invalid("volume unit")),
        }
    } else {
        require(units.get("volume").is_none(), "volume unit without a value")?;
        quality.push("NO_VOLUME");
    }
    Ok(())
}

// Determine one closed payload schema for the whole table. Split and dividend
// rows have different units and cannot share a table.
fn schema(first: &Json, units: &Json) -> Result<Vec<&'static str>> {
    let kind = first.str_field("kind")?;
    let fields: &[&'static str] = match kind {
        "Bar" => {
            units.config_fields("bar units", &["price", "volume"])?;
            code(units, "price")?;
            &["period_ns", "open", "close", "high", "low", "volume"]
        }
        "Quote" | "Trade" | "BookSnapshot" | "BookDelta" => {
            units.config_fields("market units", &["price", "size"])?;
            code(units, "price")?;
            require(
                matches!(units.str_field("size")?, "SHARES" | "BASE" | "CONTRACTS"),
                "size unit",
            )?;
            match kind {
                "Quote" => QUOTE,
                "Trade" => &["trade_id", "price", "size", "side"],
                "BookSnapshot" => &["generation", "sequence", "levels"],
                _ => &["generation", "sequence", "side", "price", "size"],
            }
        }
        "FundingRate" => {
            units.config_fields("funding units", &["rate"])?;
            require(units.str_field("rate")? == "FRACTION", "funding rate unit")?;
            &["period_ns", "rate"]
        }
        "CorporateAction" => match first.str_field("action")? {
            "DIVIDEND" => {
                units.config_fields("dividend units", &["amount"])?;
                code(units, "amount")?;
                &["action", "amount"]
            }
            "SPLIT" => {
                units.config_fields("split units", &["ratio"])?;
                require(
                    units.str_field("ratio")? == "NEW_PER_OLD",
                    "split ratio unit",
                )?;
                &["action", "ratio"]
            }
            _ => return Err(invalid("corporate action")),
        },
        "CustomObservation" => {
            units.config_fields("observation units", &["value"])?;
            code(units, "value")?;
            text(first, "name")?;
            &["name", "value"]
        }
        _ => return Err(invalid("unsupported kind")),
    };
    let mut allowed = vec![
        "schema",
        "kind",
        "event_ns",
        "visible_ns",
        "units",
        "quality",
    ];
    allowed.extend_from_slice(IDENTITY);
    allowed.extend_from_slice(fields);
    Ok(allowed)
}

fn book(row: &Json, previous: Option<&Json>, delta: bool) -> Result<()> {
    let generation = row.int_field("generation")?;
    let sequence = row.int_field("sequence")?;
    require(generation > 0 && sequence > 0, "book identity")?;
    if let Some(prior) = previous {
        let last = prior.int_field("sequence")?;
        require(
            prior.int_field("generation")? == generation
                && sequence > last
                && (!delta || sequence - last == 1),
            "book generation or sequence",
        )?;
    }
    if !delta {
        return snapshot(row);
    }
    require(matches!(row.str_field("side")?, "BID" | "ASK"), "book side")?;
    decimal(row, "price", 1)?;
    decimal(row, "size", 0)?; // Absolute size, zero deletes the level.
    Ok(())
}

fn validate_rows(rows: &[Json], pin: &str) -> Result<Json> {
    require((1..=super::MAX_ROWS).contains(&rows.len()), "row count")?;
    let first = &rows[0];
    let kind = first.str_field("kind")?;
    let units = first.get("units").ok_or_else(|| invalid("missing units"))?;
    let allowed = schema(first, units)?;
    for key in IDENTITY {
        text(first, key)?;
    }
    let mut trades = BTreeSet::new();
    let mut flags = BTreeSet::<&str>::new();
    let mut previous = None;
    let mut last_event = 0;
    let mut last_visible = 0;
    let mut model = None;
    for row in rows {
        row.config_fields("market row", &allowed)?;
        require(
            row.str_field("schema")? == "local-market-row/1"
                && row.str_field("kind")? == kind
                && row.get("units") == Some(units)
                && IDENTITY.iter().all(|key| row.get(key) == first.get(key)),
            "row schema, binding or unit change",
        )?;
        let event = row.int_field("event_ns")?;
        let visible = row.int_field("visible_ns")?;
        require(
            event >= last_event && visible >= last_visible && visible >= event,
            "event or visibility clock",
        )?;
        if previous.is_some() && !matches!(kind, "Trade" | "BookSnapshot" | "BookDelta") {
            require(event > last_event, "duplicate event time")?;
        }
        if matches!(kind, "Bar" | "FundingRate") {
            let period = row.int_field("period_ns")?;
            require(
                period > 0 && first.int_field("period_ns")? == period,
                "period",
            )?;
            if kind == "Bar" && previous.is_some() {
                require(event - last_event >= period, "overlapping bars")?;
            }
        }

        let mut expected = Vec::new();
        match kind {
            "Bar" => {
                require(
                    row.get("high").is_some() == first.get("high").is_some(),
                    "bar layout changed",
                )?;
                bar(row, units, &mut expected)?;
            }
            "Quote" => {
                quote(row)?;
            }
            "Trade" => {
                require(trades.insert(text(row, "trade_id")?), "duplicate trade")?;
                require(
                    matches!(row.str_field("side")?, "BUY" | "SELL" | "UNKNOWN"),
                    "trade side",
                )?;
                decimal(row, "price", 1)?;
                decimal(row, "size", 1)?;
            }
            "BookSnapshot" | "BookDelta" => {
                if kind == "BookSnapshot" {
                    require(
                        row.config_array("levels")?.map(Vec::len)
                            == first.config_array("levels")?.map(Vec::len),
                        "book depth changed",
                    )?;
                }
                book(row, previous, kind == "BookDelta")?;
            }
            "FundingRate" => {
                decimal(row, "rate", i64::MIN)?;
            }
            "CorporateAction" => {
                let action = row.str_field("action")?;
                require(action == first.str_field("action")?, "mixed actions")?;
                decimal(row, if action == "SPLIT" { "ratio" } else { "amount" }, 1)?;
            }
            "CustomObservation" => {
                require(
                    row.str_field("name")? == first.str_field("name")?,
                    "mixed observations",
                )?;
                decimal(row, "value", i64::MIN)?;
            }
            _ => return Err(invalid("unsupported kind")),
        }
        let quality = row
            .config_array("quality")?
            .ok_or_else(|| invalid("missing quality"))?;
        let modeled = quality.last().and_then(Json::as_str) == Some(MODELED);
        let delay = modeled.then_some(visible - event);
        if previous.is_some() {
            require(model == delay, "visibility model changed")?;
        }
        model = delay;
        if modeled {
            expected.push(MODELED);
        }
        require(
            quality
                .iter()
                .map(Json::as_str)
                .eq(expected.iter().copied().map(Some)),
            "inconsistent quality flags",
        )?;
        flags.extend(expected);
        previous = Some(row);
        last_event = event;
        last_visible = visible;
    }

    Ok(Json::object()
        .set("schema", Json::str("local-market-quality/1"))
        .set("kind", Json::str(kind))
        .set("count", Json::int(rows.len() as i64))
        .set(
            "first_ns",
            Json::str(first.int_field("event_ns")?.to_string()),
        )
        .set("last_ns", Json::str(last_event.to_string()))
        .set(
            "first_visible_ns",
            Json::str(first.int_field("visible_ns")?.to_string()),
        )
        .set("last_visible_ns", Json::str(last_visible.to_string()))
        .set("units", units.clone())
        .set(
            "quality",
            Json::array(flags.into_iter().map(Json::str).collect()),
        )
        .set("input_sha256", Json::str(pin)))
}

/// Verify the exact bytes and the entire table before returning any findings.
pub fn validate(input: impl Read, pin: &str) -> Result<Json> {
    let mut raw = Vec::new();
    input
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| invalid("input"))?;
    require(
        raw.len() <= MAX_BYTES && Digest::of(&raw).hex().eq_ignore_ascii_case(pin),
        "size or SHA-256",
    )?;
    let doc = Json::parse(std::str::from_utf8(&raw).map_err(|_| invalid("encoding"))?)?;
    doc.config_fields("market table", &["schema", "rows"])?;
    require(
        doc.str_field("schema")? == "local-market-table/1",
        "table schema",
    )?;
    let rows = doc
        .config_array("rows")?
        .ok_or_else(|| invalid("missing rows"))?;
    validate_rows(rows, pin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: &str, payload: &str) -> Json {
        Json::parse(payload)
            .unwrap()
            .set("schema", Json::str("local-market-row/1"))
            .set("kind", Json::str(kind))
            .set("provider", Json::str("A"))
            .set("source", Json::str("a"))
            .set("symbol", Json::str("XYZ"))
            .set("venue", Json::str("local"))
            .set("listing", Json::str("i17"))
            .set("event_ns", Json::int(10))
            .set("visible_ns", Json::int(15))
            .set("quality", Json::array(vec![]))
    }

    fn inspect(rows: Vec<Json>) -> Result<Json> {
        let data = Json::object()
            .set("schema", Json::str("local-market-table/1"))
            .set("rows", Json::array(rows))
            .canonical_bytes();
        validate(data.as_slice(), &Digest::of(&data).hex())
    }

    #[test]
    fn continuous_reference_cut_reconnects_only_to_fresh_independent_sources() {
        let quote = row("Quote", r#"{"units":{"price":"USD","size":"BASE"},
            "bid_price":"9","ask_price":"11","bid_size":"1","ask_size":"2"}"#);
        let trade = row("Trade", r#"{"price":"10","size":"1","side":"BUY",
            "trade_id":"f1","units":{"price":"USD","size":"BASE"}}"#);
        let spec = |alias, kind| {
            let mut s = Json::object().set("alias", Json::str(alias)).set("kind", Json::str(kind))
                .set("generation", Json::int(2)).set("first_sequence", Json::int(7))
                .set("freshness_ns", Json::int(5)).set("units", quote.get("units").unwrap().clone());
            for &key in IDENTITY {
                s = s.set(key, quote.get(key).unwrap().clone());
            }
            s
        };
        let header = Json::object().set("schema", Json::str("local-market-feed/1"))
            .set("sources", Json::array(vec![spec("q", "Quote"), spec("t", "Trade")]));
        let pin = Digest::of_json(&header).hex();
        let frame = |alias, generation, sequence, row, at| Json::object()
            .set("alias", Json::str(alias)).set("row", row)
            .set("generation", Json::int(generation)).set("sequence", Json::int(sequence))
            .set("operation", Json::str(if sequence == 1 { "RECONNECT" } else { "NEXT" }))
            .set("as_of_ns", Json::int(at)).set("received_ns", Json::int(at-1));
        let first = frame("q", 2, 7, quote.clone(), 15);
        let second = frame("t", 2, 7, trade.clone(), 15);
        let next = |row: &Json| row.clone().set("event_ns", Json::int(16)).set("visible_ns", Json::int(21));
        let third = frame("q", 3, 1, next(&quote), 21);
        let run = |last: Json| {
            let mut wire = Vec::new();
            for row in [&header, &first, &second, &last] {
                wire.extend(row.canonical_bytes());
                wire.push(b'\n');
            }
            let mut out = vec![];
            let ok = observe(wire.as_slice(), &mut out, &pin).is_ok();
            (ok, String::from_utf8(out).unwrap())
        };
        let (ok, prefix) = run(third.clone());
        assert!(ok);
        let rows: Vec<_> = prefix.lines().map(|line| Json::parse(line).unwrap()).collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].str_field("previous_sha256").unwrap(), Digest::of_json(&rows[0]).hex());
        assert_eq!(rows[2].get("frame"), Some(&third));
        for bad in [
            first.clone(),
            frame("q", 2, 9, next(&quote), 21),
            frame("q", 1, 1, next(&quote), 21),
            frame("t", 3, 1, next(&trade), 21),
            frame("q", 3, 1, quote.clone(), 15),
            third.clone().set("as_of_ns", Json::int(22)),
            third.clone().set("as_of_ns", Json::int(20)),
            third.clone().set("row", next(&quote).set("symbol", Json::str("other"))),
        ] {
            let (ok, output) = run(bad);
            assert!(!ok && output.lines().count() == 2 && prefix.starts_with(&output));
        }
    }

    #[test]
    fn reference_header_pins_idle_sources_and_the_first_period() {
        let spec = Json::parse(r#"{"alias":"one","kind":"FundingRate","generation":1,
            "first_sequence":1,"freshness_ns":10,"provider":"A","source":"a",
            "symbol":"XYZ","venue":"local","listing":"i17","period_ns":100,
            "units":{"rate":"FRACTION"}}"#).unwrap();
        let second = spec.clone().set("alias", Json::str("two")).set("period_ns", Json::int(200));
        let reading = row("FundingRate", r#"{"units":{"rate":"FRACTION"},"period_ns":100,"rate":"0.01"}"#);
        let check = |other: Json, event: Json| {
            let header = Json::object().set("schema", Json::str("local-market-feed/1"))
                .set("sources", Json::array(vec![spec.clone(), other]));
            let frame = Json::parse(r#"{"alias":"one","operation":"NEXT","generation":1,
                "sequence":1,"received_ns":12,"as_of_ns":15}"#).unwrap().set("row", event);
            let mut wire = header.canonical_bytes();
            wire.push(b'\n');
            wire.extend(frame.canonical_bytes());
            wire.push(b'\n');
            let mut out = Vec::new();
            let ok = observe(wire.as_slice(), &mut out, &Digest::of_json(&header).hex()).is_ok();
            assert_eq!(ok, !out.is_empty());
            ok
        };
        assert!(check(second.clone(), reading.clone()));
        assert!(!check(second.clone().set("units", Json::Null), reading.clone()));
        assert!(!check(second, reading.set("period_ns", Json::int(200))));
    }

    #[test]
    fn pin_and_row_binding_are_both_required() {
        assert!(printable("A\\B ' \" e\u{301}"));
        assert!(!printable("A\u{200b}B"));
        assert!(!printable("A\u{202e}B"));
        let first = row(
            "CustomObservation",
            r#"{"units":{"value":"SCORE"},"name":"s","value":"-0.00000001"}"#,
        );
        let second = first.clone().set("event_ns", Json::int(11));
        let report = inspect(vec![first.clone(), second.clone()]).unwrap();
        assert_eq!(report.str_field("last_ns").unwrap(), "11");
        assert_eq!(report.str_field("last_visible_ns").unwrap(), "15");
        let mut raw = Json::object()
            .set("schema", Json::str("local-market-table/1"))
            .set("rows", Json::array(vec![first.clone()]))
            .canonical_bytes();
        let pin = Digest::of(&raw).hex();
        raw.push(b'\n');
        assert!(validate(raw.as_slice(), &pin).is_err());
        for (key, value) in [
            ("visible_ns", Json::int(14)),
            ("event_ns", Json::int(16)),
            ("event_ns", Json::int(10)),
            ("name", Json::str("different")),
            ("source", Json::str("other")),
            ("schema", Json::str("local-market-row/2")),
            ("units", Json::object().set("value", Json::str("USD"))),
            ("extra", Json::Null),
        ] {
            assert!(
                inspect(vec![first.clone(), second.clone().set(key, value)]).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn bar_quality_and_delay_must_agree_with_data() {
        let flags = Json::array(vec![
            Json::str("PARTIAL_OHLC"),
            Json::str("UNKNOWN_VOLUME_UNIT"),
            Json::str(MODELED),
        ]);
        let first = row("Bar", r#"{"units":{"price":"USD","volume":"UNKNOWN"},"open":"40","close":"42","volume":"0","period_ns":10}"#)
            .set("quality",flags);
        let second = first
            .clone()
            .set("event_ns", Json::int(20))
            .set("visible_ns", Json::int(25));
        assert_eq!(
            inspect(vec![first.clone(), second.clone()])
                .unwrap()
                .get("quality")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert!(inspect(vec![
            first.clone(),
            second.clone().set("visible_ns", Json::int(26))
        ])
        .is_err());
        assert!(inspect(vec![
            first.clone(),
            second
                .set("event_ns", Json::int(19))
                .set("visible_ns", Json::int(24))
        ])
        .is_err());
        assert!(inspect(vec![first.clone().set("quality", Json::array(vec![]))]).is_err());
        let full = first
            .set(
                "quality",
                Json::array(vec![Json::str("UNKNOWN_VOLUME_UNIT")]),
            )
            .set("low", Json::str("40"))
            .set("high", Json::str("42"));
        inspect(vec![full.clone()]).unwrap();
        let partial = row("Bar", r#"{"units":{"price":"USD","volume":"UNKNOWN"},"open":"40","close":"42","volume":"0","period_ns":10}"#)
            .set("quality",Json::array(vec![Json::str("PARTIAL_OHLC"), Json::str("UNKNOWN_VOLUME_UNIT")]))
            .set("event_ns",Json::int(20)).set("visible_ns",Json::int(25));
        assert!(inspect(vec![full.clone(), partial]).is_err());
        assert!(inspect(vec![full.set("high", Json::str("41"))]).is_err());
    }

    #[test]
    fn trade_ids_disambiguate_ties_and_quotes_must_be_open() {
        let trade = row(
            "Trade",
            r#"{"units":{"price":"USD","size":"BASE"},"trade_id":"1","price":"41","size":"5","side":"BUY"}"#,
        );
        inspect(vec![
            trade.clone(),
            trade.clone().set("trade_id", Json::str("2")),
        ])
        .unwrap();
        assert!(inspect(vec![trade.clone(), trade]).is_err());
        let top = row(
            "Quote",
            r#"{"units":{"price":"USD","size":"SHARES"},"bid_price":"39","ask_price":"40","bid_size":"1","ask_size":"2"}"#,
        );
        inspect(vec![top.clone()]).unwrap();
        assert!(inspect(vec![top.set("bid_price", Json::str("40"))]).is_err());
    }

    #[test]
    fn snapshots_allow_skips_but_deltas_require_continuity() {
        let snap = row(
            "BookSnapshot",
            r#"{"units":{"price":"USD","size":"BASE"},"generation":1,"sequence":4,"levels":[{"bid_price":"1","bid_size":"2","ask_price":"3","ask_size":"2"}]}"#,
        );
        inspect(vec![
            snap.clone(),
            snap.clone().set("sequence", Json::int(6)),
        ])
        .unwrap();
        let level = snap.config_array("levels").unwrap().unwrap()[0].clone();
        let lower = level
            .clone()
            .set("bid_price", Json::str("0.5"))
            .set("ask_price", Json::str("4"));
        let deeper = snap
            .clone()
            .set("sequence", Json::int(6))
            .set("levels", Json::array(vec![level.clone(), lower]));
        inspect(vec![deeper.clone()]).unwrap();
        assert!(inspect(vec![snap.clone(), deeper]).is_err());
        assert!(inspect(vec![
            snap.set("levels", Json::array(vec![level.clone(), level]))
        ])
        .is_err());
        let delta = row(
            "BookDelta",
            r#"{"units":{"price":"USD","size":"BASE"},"generation":1,"sequence":4,"side":"ASK","price":"3","size":"0"}"#,
        );
        let next = delta.clone().set("sequence", Json::int(5));
        inspect(vec![delta.clone(), next.clone()]).unwrap();
        assert!(inspect(vec![
            delta.clone(),
            next.clone().set("generation", Json::int(2))
        ])
        .is_err());
        assert!(inspect(vec![delta, next.set("sequence", Json::int(6))]).is_err());
    }

    #[test]
    fn signed_funding_and_positive_corporate_actions_use_exact_units() {
        let rate = row(
            "FundingRate",
            r#"{"units":{"rate":"FRACTION"},"rate":"-0.0001","period_ns":100}"#,
        );
        inspect(vec![rate.clone()]).unwrap();
        for bad in ["-0", "0.000000001", "1.0", "1e-2", "92233720368.54775808"] {
            assert!(inspect(vec![rate.clone().set("rate", Json::str(bad))]).is_err());
        }
        let split = row(
            "CorporateAction",
            r#"{"units":{"ratio":"NEW_PER_OLD"},"action":"SPLIT","ratio":"0.5"}"#,
        );
        let dividend = row(
            "CorporateAction",
            r#"{"units":{"amount":"USD"},"action":"DIVIDEND","amount":"2"}"#,
        );
        inspect(vec![split.clone()]).unwrap();
        inspect(vec![dividend.clone()]).unwrap();
        assert!(inspect(vec![split.set("ratio", Json::str("0"))]).is_err());
        assert!(inspect(vec![
            dividend.set("units", Json::object().set("amount", Json::str("UNKNOWN")))
        ])
        .is_err());
    }
}
