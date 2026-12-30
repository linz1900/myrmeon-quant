//! A series is a bounded operator delegation. The original document, including
//! the account, full strategy and caps, is the credential approval identity.
//! The Service resolves the public claims itself. No client-supplied mapping
//! is accepted on a production lane.
use super::{series, Result};
use myrmeon_core::{
    ids::{Digest, InstrumentId},
    json::Json,
    market::ChannelKind,
    strategy::StrategyManifest,
    Cash, Price, Qty,
};
use serde_json::{json, Value};

fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing {k}").into())
}
fn integer(v: &Value, k: &str) -> Result<i64> {
    v[k].as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("positive {k} required").into())
}
fn document(v: &Value) -> Result<Json> {
    Ok(Json::parse(&v.to_string())?)
}

// Standalone v2 stays loopback-only. Live pairs are internal projections of v3.
// Independently validate both templates through v1 and retain the outer digest.
fn pair(src: &Json) -> Result<Option<(Json, Json)>> {
    let scope = src.get("series_authority").ok_or("series_authority")?;
    if scope.str_field("schema")? != "interval-series-authority/2" {
        return Ok(None);
    }
    if !matches!(src.str_field("mode")?, "LIVE_CONTROLLED" | "LIVE") {
        return Err("series v2 requires LIVE_CONTROLLED".into());
    }
    let mut v: Value = serde_json::from_str(&src.canonical_string())?;
    let p = &mut v["series_authority"];
    let second = p
        .as_object_mut()
        .ok_or("scope")?
        .remove("alternate")
        .ok_or("alternate")?;
    if second.as_object().is_none_or(|a| a.len() != 2)
        || required(&second, "outcome")? == required(p, "outcome")?
        || integer(p, "count")? > 16
        || p["template"]["strategy"] != second["template"]["strategy"]
        || p["template"]["plan"]["actions"][0]["total_pusd"]
            != second["template"]["plan"]["actions"][0]["total_pusd"]
    {
        return Err("expected two distinct outcomes with one strategy and budget".into());
    }
    p["schema"] = json!("interval-series-authority/1");
    let first = document(&v)?;
    v["series_authority"]["template"] = second["template"].clone();
    v["series_authority"]["outcome"] = second["outcome"].clone();
    Ok(Some((first, document(&v)?)))
}
pub(crate) fn rolling(src: &Json) -> bool {
    src.get("series_authority")
        .and_then(|a| a.str_field("schema").ok())
        == Some("interval-series-authority/3")
}

/// Validate the complete time envelope before any lookup or local file access.
/// The result is a single template pair without a caller-supplied market map.
fn project_window(src: &Json, index: i64) -> Result<Value> {
    let mut value: Value = serde_json::from_str(&src.canonical_string())?;
    let p = &value["series_authority"];
    let first = integer(p, "first_ns")?;
    let period = integer(p, "period_ns")?;
    let count = integer(p, "count")?;
    let expires = integer(p, "expires_at_ns")?;
    if !rolling(src)
        || !(value["mode"] == "LIVE_CONTROLLED"
            || (value["mode"] == "LIVE"
                && value["discovery"] == "PUBLIC_READ_ONLY"
                && value.get("controlled_discovery").is_none()
                && value["venue"]["adapter"] == "POLYMARKET_NATIVE_LIVE"))
        || !(1..=288).contains(&count)
        || !(0..count).contains(&index)
        || period.checked_mul(count).and_then(|n| first.checked_add(n)) != Some(expires)
        || value.get("controlled_markets").is_some()
    {
        return Err("controlled rolling scope or window".into());
    }
    let managed = match value.get("series_reader").and_then(Value::as_str) {
        None if value.get("series_reader").is_none() => false,
        Some("PUBLIC_READ_ONLY") => true,
        _ => return Err("series_reader must be PUBLIC_READ_ONLY or absent".into()),
    };
    if let Some(ws) = value.get("controlled_reader_ws") {
        if !managed
            || value["mode"] != "LIVE_CONTROLLED"
            || !ws
                .as_str()
                .and_then(|s| s.strip_prefix("ws://"))
                .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
                .is_some_and(|a| a.ip().is_loopback() && a.port() != 0)
        {
            return Err("controlled_reader_ws requires a controlled local socket".into());
        }
    }
    if value["recovery"]["interval_resume"] == "LIVE_NEXT_WINDOW" {
        let recovery = &value["recovery"];
        if value["mode"] != "LIVE"
            || !managed
            || value["allow_auto_recovery"] != true
            || value["execution_risk"]["account_watch"] != true
            || required(recovery, "account_witness")?.is_empty()
            || required(recovery, "venue_tape")?.is_empty()
        {
            return Err("LIVE_NEXT_WINDOW requires approved managed readers, external recovery and account watch".into());
        }
    }
    let at = first + index * period;
    let p = &mut value["series_authority"];
    p["schema"] = json!("interval-series-authority/2");
    p["first_ns"] = json!(at);
    p["expires_at_ns"] = json!(at + period);
    p["count"] = json!(1);
    value
        .as_object_mut()
        .unwrap()
        .remove("controlled_discovery");
    Ok(value)
}

/// Derive exactly one pair. Metadata can never change its time or budget.
pub(crate) fn derive_window(src: &Json, index: i64, metadata: &str) -> Result<Json> {
    let value = project_window(src, index)?;
    if metadata.len() > 262144 {
        return Err("oversized market proof".into());
    }
    let p = src.get("series_authority").ok_or("series_authority")?;
    let first = p.int_field("first_ns")?;
    let expires = p.int_field("expires_at_ns")?;
    let period = p.int_field("period_ns")?;

    let mut full: Value = serde_json::from_str(
        &expand_inner(&document(&value)?, Some(metadata))?.canonical_string(),
    )?;
    let scope = Digest::of_json(src).hex();
    let spec = &mut full["interval_paper"];
    spec["rolling"] =
        json!({"scope":scope,"first_ns":first,"period_ns":period,"expires_at_ns":expires});
    for (i, row) in spec["slots"]
        .as_array_mut()
        .ok_or("slots")?
        .iter_mut()
        .enumerate()
    {
        row["id"] = json!(format!(
            "{}-{index}",
            if i == 0 { "period" } else { "alternate" }
        ));
    }
    let pin = crate::interval_paper::Pin::compile(&document(spec)?, src.str_field("logical_run")?)?;
    let m = StrategyManifest::from_json(pin.install.get("manifest").ok_or("manifest")?)?;
    let grant = &mut full["execution_authorizations"][0];
    grant["strategy_version"] = json!(m.strategy_version);
    grant["manifest_digest"] = json!(m.digest().hex());
    grant["authorization_ref"] = json!(scope);
    if src.str_field("mode")? == "LIVE" {
        grant["expires_at_ns"] = json!(expires);
        grant["program_digest"] =
            json!(Digest::of_json(pin.install.get("program").ok_or("program")?).hex());
    }
    document(&full)
}
pub(crate) fn discover(src: &Json, index: i64) -> Result<String> {
    let window = project_window(src, index)?;
    inspect_inner(&document(&window)?, true)?;
    let p = src.get("series_authority").ok_or("missing series")?;
    let first = p.int_field("first_ns")?;
    let d = p.int_field("period_ns")?;
    let start = first
        .checked_add(index.checked_mul(d).ok_or("time overflow")?)
        .ok_or("time overflow")?;
    let dir = if src.str_field("mode")? == "LIVE" {
        "PUBLIC_READ_ONLY"
    } else {
        src.str_field("controlled_discovery")?
    };
    if dir == "PUBLIC_READ_ONLY" {
        let client = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .proxy(crate::exchange_network::http_proxy()?)
                .max_redirects(0)
                .timeout_global(Some(std::time::Duration::from_secs(6)))
                .build(),
        );
        let family = p.str_field("family")?;
        if !family.ends_with('-')
            || !family
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("invalid family".into());
        }
        return series::lookup_proof(&client, family, start, d);
    }
    let path = std::path::Path::new(dir).join(format!("{start}.json"));
    if !path.is_absolute() || std::fs::metadata(&path)?.len() > 262144 {
        return Err("controlled discovery file".into());
    }
    Ok(std::fs::read_to_string(path)?)
}

pub(crate) fn inspect(src: &Json) -> Result<Json> {
    crate::service::ServiceConfig::require_current_opening(src)?;
    inspect_inner(src, false)
}
fn inspect_inner(src: &Json, projection: bool) -> Result<Json> {
    if rolling(src) {
        let window = project_window(src, 0)?;
        let projection = inspect_inner(&document(&window)?, true)?;
        let p = src.get("series_authority").ok_or("series_authority")?;
        let mut summary = Json::object()
            .set("mode", Json::str(src.str_field("mode")?))
            .set(
                "account_id",
                Json::str(
                    projection
                        .get("first")
                        .ok_or("missing first")?
                        .str_field("account_id")?,
                ),
            )
            .set("authority", Json::str("interval-series-authority/3"))
            .set(
                "series_reader",
                src.get("series_reader")
                    .cloned()
                    .unwrap_or(Json::str("EXTERNAL")),
            )
            .set(
                "interval_resume",
                src.get("recovery")
                    .and_then(|r| r.get("interval_resume"))
                    .cloned()
                    .unwrap_or(Json::str("MANUAL")),
            )
            .set("lane_sha256", Json::str(Digest::of_json(src).hex()));
        for key in [
            "first_ns",
            "period_ns",
            "count",
            "expires_at_ns",
            "max_spend_pusd",
            "family",
            "series_slug",
            "resolution_source",
        ] {
            summary = summary.set(
                key,
                p.get(key).ok_or("missing rolling scope field")?.clone(),
            );
        }
        for side in ["first", "alternate"] {
            let row = projection.get(side).ok_or("missing direction")?;
            let mut terms = Json::object();
            for key in [
                "account_id",
                "strategy",
                "outcome",
                "template_digest",
                "per_window_pusd",
                "max_price",
                "time_in_force",
                "fee_upper_bps",
            ] {
                terms = terms.set(key, row.get(key).ok_or("missing direction field")?.clone());
            }
            summary = summary.set(side, terms);
        }
        return Ok(summary);
    }
    if let Some((first, second)) = pair(src)? {
        if !projection && src.str_field("mode")? == "LIVE" {
            return Err("paired LIVE requires rolling v3".into());
        }
        return Ok(Json::object()
            .set("mode", Json::str(src.str_field("mode")?))
            .set("authority", Json::str("interval-series-authority/2"))
            .set("lane_sha256", Json::str(Digest::of_json(src).hex()))
            .set("first", inspect(&first)?)
            .set("alternate", inspect(&second)?));
    }
    let scope = src.get("series_authority").ok_or("series_authority")?;
    scope.config_fields(
        "series_authority",
        &[
            "schema",
            "family",
            "series_slug",
            "resolution_source",
            "outcome",
            "first_ns",
            "period_ns",
            "count",
            "expires_at_ns",
            "max_spend_pusd",
            "template",
        ],
    )?;
    let v: Value = serde_json::from_str(&src.canonical_string())?;
    let p = &v["series_authority"];
    let t = &p["template"];
    let live = v["mode"] == "LIVE";
    let start = integer(p, "first_ns")?;
    let d = integer(p, "period_ns")?;
    let count = integer(p, "count")?;
    let end = integer(p, "expires_at_ns")?;
    let family = required(p, "family")?;
    let id = required(t, "strategy")?;
    let domain = &v["domain"];
    let base = &v["venue"];
    let action = &t["plan"]["actions"][0];
    let total = Cash::parse(required(action, "total_pusd")?)?;
    let cap = Cash::parse(required(p, "max_spend_pusd")?)?;
    if p["schema"] != "interval-series-authority/1"
        || !matches!(v["mode"].as_str(), Some("LIVE" | "LIVE_CONTROLLED"))
        || domain["product"] != "PREDICTION_CLAIM"
        || domain["venue"] != "polymarket"
        || v["quote"] != "pUSD"
        || (live
            && (v.get("controlled_markets").is_some()
                || base["adapter"] != "POLYMARKET_NATIVE_LIVE"))
        || (!live && base["adapter"] != "POLYMARKET_NATIVE_LOOPBACK")
        || !family.ends_with('-')
        || !family
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || start % series::S != 0
        || d % series::S != 0
        || d > 43200 * series::S
        || count > 32
        || start.checked_add(count * d) != Some(end)
        || !total.is_positive()
        || total > cap
        || t["fee_bps"] != v["fee_bps"]
        || t["order_deadline_ns"] != v["order_deadline_ns"]
        || !matches!(t["time_in_force"].as_str(), Some("FAK" | "FOK"))
        || action["attempts"] != 1
        || action.get("shares").is_some()
        || t["plan"]["actions"].as_array().map(Vec::len) != Some(1)
        || t["plan"]["sources"][required(action, "target")?]["binding"] != "$outcome"
        || t.get("market").is_some()
        || t.get("schema").is_some()
        || [
            "execution_authorizations",
            "interval_paper",
            "base",
            "single_contract",
        ]
        .iter()
        .any(|k| v.get(k).is_some())
        || domain.get("instrument").is_some()
        || domain.get("spot_instruments").is_some()
        || base.get("claims").is_some()
        || v["balances"]
            .as_object()
            .is_none_or(|b| b.len() != 1 || !b.contains_key("pUSD"))
        || v["allocations"].as_array().map(Vec::len) != Some(1)
        || v["allocations"][0]["strategy"] != id
        || v["allocations"][0]["asset"] != "pUSD"
        || cap > Cash::parse(required(&v["allocations"][0], "amount")?)?
        || v.get("strategy_management").is_some()
        || v.get("inventory")
            .is_some_and(|i| !i.as_array().is_some_and(Vec::is_empty))
    {
        return Err(
            "series authority requires explicit, exclusive account, template, windows and budget"
                .into(),
        );
    }
    required(p, "series_slug")?;
    required(p, "resolution_source")?;
    required(p, "outcome")?;
    document(
        &json!({"mode":v["mode"],"account_id":required(domain,"account")?,"product":domain["product"],"venue":domain["venue"],
        "authority":"interval-series-authority/1","lane_sha256":Digest::of_json(src).hex(),"strategy":id,
        "family":family,"series_slug":p["series_slug"],"resolution_source":p["resolution_source"],"outcome":p["outcome"],
        "first_ns":start,"period_ns":d,"count":count,"expires_at_ns":end,"max_spend_pusd":p["max_spend_pusd"],
        "per_window_pusd":action["total_pusd"],"max_price":t["max_price"],"time_in_force":t["time_in_force"],
        "fee_upper_bps":t["fee_bps"],"template_digest":Digest::of_json(&document(t)?).hex()}),
    )
}

pub(crate) fn expand(src: &Json) -> Result<Json> {
    if rolling(src) {
        return derive_window(src, 0, &discover(src, 0)?);
    }
    expand_inner(src, None)
}
fn expand_inner(src: &Json, proof: Option<&str>) -> Result<Json> {
    let summary = inspect_inner(src, proof.is_some())?;
    if let Some((first, second)) = pair(src)? {
        let mut a: Value = serde_json::from_str(&expand_inner(&first, proof)?.canonical_string())?;
        let b: Value = serde_json::from_str(&expand_inner(&second, proof)?.canonical_string())?;
        let base = b["base"].clone();
        let strategy = a["interval_paper"]["strategy"].clone();
        let extra = a["domain"]["spot_instruments"]
            .as_array_mut()
            .ok_or("instruments")?;
        extra.push(json!({"instrument":base,"base":base,"quote":"pUSD","strategies":[strategy]}));
        extra.extend(
            b["domain"]["spot_instruments"]
                .as_array()
                .ok_or("alternate instruments")?
                .iter()
                .cloned(),
        );
        for row in b["venue"]["claims"].as_array().ok_or("claims")? {
            a["venue"]["claims"]
                .as_array_mut()
                .ok_or("claims")?
                .push(row.clone())
        }
        for row in b["market_sources"].as_array().ok_or("sources")? {
            let sources = a["market_sources"].as_array_mut().ok_or("sources")?;
            if !sources.contains(row) {
                sources.push(row.clone())
            }
        }
        for (k, v) in b["balances"].as_object().ok_or("balances")? {
            if k != "pUSD" {
                if !a["balances"][k].is_null() {
                    return Err("duplicate instrument".into());
                }
                a["balances"][k] = v.clone();
            }
        }
        let slots = a["interval_paper"]["slots"].take();
        let mut paired = vec![];
        for (i, row) in slots.as_array().ok_or("slots")?.iter().enumerate() {
            let mut alt = b["interval_paper"]["slots"][i].clone();
            alt["id"] = json!(format!("alternate-{i}"));
            paired.extend([row.clone(), alt]);
        }
        a["interval_paper"]["slots"] = json!(paired);
        a["interval_paper"]["schema"] = json!(if src.str_field("mode")? == "LIVE" {
            "interval-live/3"
        } else {
            "interval-controlled/3"
        });
        let pin = crate::interval_paper::Pin::compile(
            &document(&a["interval_paper"])?,
            required(&a, "logical_run")?,
        )?;
        let m = StrategyManifest::from_json(pin.install.get("manifest").ok_or("manifest")?)?;
        let grant = &mut a["execution_authorizations"][0];
        grant["strategy_version"] = json!(m.strategy_version);
        grant["authorization_ref"] = json!(summary.str_field("lane_sha256")?);
        grant["manifest_digest"] = json!(m.digest().hex());
        if src.str_field("mode")? == "LIVE" {
            grant["program_digest"] =
                json!(Digest::of_json(pin.install.get("program").ok_or("program")?).hex());
        }
        return document(&a);
    }
    let mut v: Value = serde_json::from_str(&src.canonical_string())?;
    let p = v["series_authority"].take();
    let t = &p["template"];
    let live = v["mode"] == "LIVE";
    let id = required(t, "strategy")?;
    let action = &t["plan"]["actions"][0];
    let label = required(&p, "outcome")?;
    let family = required(&p, "family")?;
    let d = integer(&p, "period_ns")?;
    let first = integer(&p, "first_ns")?;
    let client = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .proxy(if live {
                crate::exchange_network::http_proxy()?
            } else {
                None
            })
            .timeout_global(Some(std::time::Duration::from_secs(6)))
            .max_redirects(0)
            .build(),
    );
    let mut slots = vec![];
    let mut claims = vec![];
    let mut additional = vec![];
    let mut sources = v["market_sources"]
        .as_array()
        .cloned()
        .ok_or("explicit reference sources required")?;
    for i in 0..integer(&p, "count")? {
        let start = first + i * d;
        let c = if let Some(raw) = proof {
            if integer(&p, "count")? != 1 {
                return Err("proof requires one window".into());
            }
            let m: Value = serde_json::from_str(raw)?;
            series::contract(&m["gamma"], &m["clob"], family, start, d)?
        } else if live {
            series::lookup(&client, family, start, d)?
        } else {
            let m: Value = serde_json::from_str(
                v["controlled_markets"][i as usize]
                    .as_str()
                    .ok_or("missing loopback metadata")?,
            )?;
            series::contract(&m["gamma"], &m["clob"], family, start, d)?
        };
        if !c.eligible
            || c.family_id.as_deref() != p["series_slug"].as_str()
            || c.oracle.as_deref() != p["resolution_source"].as_str()
            || c.bps > integer(t, "fee_bps")?
            || Price::parse(&c.tick)? != Price::parse(required(t, "tick")?)?
            || Qty::parse(&c.minimum)? > Qty::parse(required(t, "min_qty")?)?
        {
            return Err(format!("slot {i}: outside series approval or market unavailable").into());
        }
        let binding = c.market.bindings.get(label).ok_or("unknown outcome")?;
        let ins = binding.split('/').nth(2).ok_or("instrument")?;
        if i == 0 {
            v["base"] = json!(ins);
            v["domain"]["instrument"] = json!(ins)
        } else {
            additional.push(json!({"instrument":ins,"base":ins,"quote":"pUSD","strategies":[id]}))
        }
        sources.push(json!({"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":ins,"authorized_scope":"data:public:polymarket"}));
        v["balances"][ins] = json!("0");
        claims.push(json!({"market":c.wire,"asset_id":c.assets[label],"tick_size":t["tick"],"fee_upper_bps":t["fee_bps"]}));
        let mut slot = t.clone();
        slot["schema"] = json!(if live {
            "interval-live/1"
        } else {
            "interval-controlled/1"
        });
        slot["market"] = c.wire;
        let target = required(action, "target")?;
        slot["plan"]["sources"][target]["binding"] = json!(binding);
        slot["plan"]["clock"]["start_ns"] = json!(start);
        slot["plan"]["clock"]["end_ns"] = json!(start + d);
        slot["plan"]["session"] = json!(format!("series-{start}"));
        let (_, descriptors) = myrmeon_core::wire_capabilities::prediction_market_feed(
            &InstrumentId::new(ins)?,
            "data:public:polymarket",
            1,
        )?;
        for mut b in descriptors {
            if matches!(
                b.channel,
                ChannelKind::BookSnapshot | ChannelKind::BookDelta
            ) {
                b.freshness_ns = integer(&slot["plan"]["sources"][target], "max_age_ns")?;
                slot["bindings"]
                    .as_array_mut()
                    .ok_or("bindings")?
                    .push(serde_json::from_str(&b.to_json().canonical_string())?);
            }
        }
        slots.push(json!({"id":format!("period-{i}"),"priority":i,"market":slot["market"],"max_unhedged":action["total_pusd"],"spec":slot}));
    }
    v["interval_paper"] = json!({"schema":if live{"interval-live/2"}else{"interval-controlled/2"},"strategy":id,"slots":slots,"max_loss":p["max_spend_pusd"]});
    v["market_sources"] = json!(sources);
    v["venue"]["claims"] = json!(claims);
    v["domain"]["spot_instruments"] = json!(additional);
    let pin = crate::interval_paper::Pin::compile(
        &document(&v["interval_paper"])?,
        required(&v, "logical_run")?,
    )?;
    let manifest = StrategyManifest::from_json(pin.install.get("manifest").ok_or("manifest")?)?;
    let mut grant = json!({"schema":"myrmeon-strategy-execution-authorization/1","authorization_ref":summary.str_field("lane_sha256")?,
        "strategy_id":id,"strategy_version":manifest.strategy_version,"manifest_digest":manifest.digest().hex(),
        "max_order_deadline_ns":t["order_deadline_ns"],"auth_generation":1});
    if live {
        grant["expires_at_ns"] = p["expires_at_ns"].clone();
        grant["program_digest"] =
            json!(Digest::of_json(pin.install.get("program").ok_or("program")?).hex());
    }
    v["execution_authorizations"] = json!([grant]);
    v.as_object_mut().unwrap().remove("controlled_markets");
    v.as_object_mut().unwrap().remove("series_authority");
    document(&v)
}

/// Public projection only. Never opens a credential store or sends an order.
pub fn prepare() -> Result<()> {
    let path = std::env::args().nth(2).ok_or("missing series lane")?;
    let src = crate::jsonutil::load(std::path::Path::new(&path))?;
    let full = expand(&src)?;
    let result = Json::object()
        .set("scope", inspect(&src)?)
        .set(
            "interval_paper",
            full.get("interval_paper").unwrap().clone(),
        )
        .set(
            "claims",
            full.get("venue").unwrap().get("claims").unwrap().clone(),
        );
    println!("{}", result.canonical_string());
    Ok(())
}

#[test]
fn controlled_pair_has_one_budget_and_no_production_authority() -> Result<()> {
    let mut plan: Value = serde_json::from_str(include_str!(
        "../../../../examples/interval/series-paper.json"
    ))?;
    plan = plan["calendar"]["template"].take();
    plan["sources"]["y"]["binding"] = json!("$outcome");
    let t = json!({"strategy":"paired","plan":plan,"bindings":[],"time_in_force":"FAK","fee_bps":500,
        "tick":"0.01","step":"0.000001","min_qty":"5","max_price":"0.90","order_deadline_ns":1000000000});
    let id = format!("0x{:064x}", 256);
    let market = json!({"gamma":{"id":"10","version":"v2","conditionId":id,"slug":"sample-300",
        "eventStartTime":"1970-01-01T00:05:00Z","endDate":"1970-01-01T00:10:00Z","negRisk":false,
        "events":[{"slug":"sample-300","seriesSlug":"sample"}],"resolutionSource":"oracle",
        "outcomes":["Up","Down"],"positionIds":["256","257"],"clobTokenIds":["256","257"],
        "feesEnabled":true,"feeSchedule":{"rate":0.05,"exponent":1},"active":true,"closed":false,
        "enableOrderBook":true,"acceptingOrders":true,"resolutionStatus":"active"},
        "clob":{"v":"v2","c":id,"ao":true,"mos":5,"mts":0.01,"fd":{"e":1,"to":true,"r":0.05},
        "t":[{"t":"256","o":"Up"},{"t":"257","o":"Down"}]}});
    let mut v = json!({"mode":"LIVE_CONTROLLED","logical_run":"paired-sim","domain":{"account":"simulation","product":"PREDICTION_CLAIM","venue":"polymarket"},
        "venue":{"adapter":"POLYMARKET_NATIVE_LOOPBACK"},"balances":{"pUSD":"50"},"quote":"pUSD","market_sources":[],
        "allocations":[{"asset":"pUSD","amount":"50","strategy":"paired"}],"controlled_markets":[market.to_string()],
        "order_deadline_ns":1000000000,"fee_bps":500,"series_authority":{"schema":"interval-series-authority/2","first_ns":300000000000i64,
        "period_ns":300000000000i64,"expires_at_ns":600000000000i64,"count":1,"family":"sample-","series_slug":"sample","resolution_source":"oracle",
        "max_spend_pusd":"15","outcome":"Up","template":t,"alternate":{"outcome":"Down","template":t}}});
    let full = expand(&document(&v)?)?;
    let d: Value = serde_json::from_str(&full.canonical_string())?;
    assert_eq!(d["interval_paper"]["slots"].as_array().unwrap().len(), 2);
    assert_eq!(d["venue"]["claims"].as_array().unwrap().len(), 2);
    assert_eq!(d["interval_paper"]["max_loss"], "15");
    assert_eq!(d["allocations"].as_array().unwrap().len(), 1);
    assert_eq!(
        d["execution_authorizations"][0]["authorization_ref"],
        Digest::of_json(&document(&v)?).hex()
    );
    let mut rolling = v.clone();
    rolling
        .as_object_mut()
        .unwrap()
        .remove("controlled_markets");
    rolling["controlled_discovery"] = json!("PUBLIC_READ_ONLY");
    rolling["series_authority"]["schema"] = json!("interval-series-authority/3");
    rolling["series_authority"]["count"] = json!(288);
    rolling["series_authority"]["expires_at_ns"] = json!(289 * 300_000_000_000i64);
    let src = document(&rolling)?;
    let summary = inspect(&src)?;
    assert_eq!(summary.int_field("count")?, 288);
    assert_eq!(
        summary.get("alternate").unwrap().str_field("outcome")?,
        "Down"
    );
    assert_eq!(
        summary.str_field("lane_sha256")?,
        Digest::of_json(&src).hex()
    );
    assert!(derive_window(&src, 0, &market.to_string()).is_ok());
    assert!(derive_window(&src, 1, &market.to_string()).is_err());
    assert!(project_window(&src, 287).is_ok());
    assert!(discover(&src, 288).is_err());
    assert!(discover(&src, -1).is_err());
    rolling["mode"] = json!("LIVE");
    // Reach the adapter and discovery checks with a current account opening.
    rolling["account_schema"] = json!("myrmeon-account/2");
    assert!(inspect(&document(&rolling)?).is_err());
    rolling["venue"]["adapter"] = json!("POLYMARKET_NATIVE_LIVE");
    rolling["discovery"] = json!("PUBLIC_READ_ONLY");
    assert!(inspect(&document(&rolling)?).is_err());
    rolling
        .as_object_mut()
        .unwrap()
        .remove("controlled_discovery");
    let mut retired = rolling.clone();
    retired.as_object_mut().unwrap().remove("account_schema");
    let rejection = inspect(&document(&retired)?).unwrap_err();
    assert!(rejection.to_string().contains("REINITIALIZE_REQUIRED"));
    let live = document(&rolling)?;
    let summary = inspect(&live)?;
    assert_eq!(summary.str_field("account_id")?, "simulation");
    assert_eq!(summary.str_field("mode")?, "LIVE");
    assert!(inspect(&document(&project_window(&live, 0)?)?).is_err());
    let full = derive_window(&live, 0, &market.to_string())?;
    let spec = full.get("interval_paper").unwrap();
    assert_eq!(spec.str_field("schema")?, "interval-live/3");
    let pin = crate::interval_paper::Pin::compile(spec, "paired-sim")?;
    let grant = &full
        .get("execution_authorizations")
        .unwrap()
        .as_array()
        .unwrap()[0];
    assert_eq!(
        grant.str_field("program_digest")?,
        Digest::of_json(pin.install.get("program").unwrap()).hex()
    );
    assert_eq!(grant.int_field("expires_at_ns")?, 289 * 300_000_000_000i64);
    assert_eq!(
        grant.str_field("authorization_ref")?,
        Digest::of_json(&live).hex()
    );
    let mut auto = rolling.clone();
    auto["series_reader"] = json!("PUBLIC_READ_ONLY");
    auto["recovery"] = json!({"interval_resume":"LIVE_NEXT_WINDOW","account_witness":"account","venue_tape":"tape"});
    assert!(inspect(&document(&auto)?).is_err());
    auto["allow_auto_recovery"] = json!(true);
    assert!(inspect(&document(&auto)?).is_err());
    auto["execution_risk"] = json!({"account_watch":true});
    let signed = inspect(&document(&auto)?)?;
    assert_eq!(signed.str_field("interval_resume")?, "LIVE_NEXT_WINDOW");
    assert_ne!(
        signed.str_field("lane_sha256")?,
        summary.str_field("lane_sha256")?
    );
    auto["controlled_reader_ws"] = json!("ws://127.0.0.1:10001");
    assert!(inspect(&document(&auto)?).is_err());
    rolling["controlled_markets"] = json!([market.to_string()]);
    assert!(inspect(&document(&rolling)?).is_err());
    let mut skewed = v.clone();
    skewed["series_authority"]["alternate"]["template"]["plan"]["clock"]["late_budget_ns"] =
        json!(1);
    assert!(expand(&document(&skewed)?).is_err());
    v["series_authority"]["alternate"]["outcome"] = json!("Up");
    assert!(expand(&document(&v)?).is_err());
    v["series_authority"]["alternate"]["outcome"] = json!("Down");
    v["mode"] = json!("LIVE");
    assert!(expand(&document(&v)?).is_err());
    Ok(())
}
