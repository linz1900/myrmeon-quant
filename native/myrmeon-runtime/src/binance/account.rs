use myrmeon_core::error::{EconError, Result};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{AssetId, InstrumentId, Product};
use myrmeon_core::json::Json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::{Client, RequestSpec, invalid};
use ureq_proto::http::Method;

fn get(path: &'static str) -> RequestSpec {
    RequestSpec {
        method: Method::GET,
        path,
        fields: Vec::new(),
    }
}

fn cash(row: &Json, field: &str) -> Result<Cash> {
    let value = row.str_field(field)?;
    Cash::parse(if value.contains('.') {
        value.trim_end_matches('0').trim_end_matches('.')
    } else {
        value
    })
}

fn balance_rows<'a>(value: &'a Json, name: &'static str) -> Result<&'a [Json]> {
    value
        .get(name)
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("unresolved native balance snapshot"))
}

fn balances(rows: &[Json], fields: &[&str]) -> Result<()> {
    let mut observed = BTreeSet::new();
    for row in rows {
        if !observed.insert(AssetId::new(row.str_field("asset")?)?) {
            return Err(invalid("duplicate native balance asset"));
        }
        for field in fields {
            cash(row, field)?;
        }
    }
    Ok(())
}

impl Client {
    pub(super) fn verified_account(&self) -> Result<String> {
        account_identity(self.scope.product, |spec| self.read_query(spec))
    }

    pub(super) fn verify_position_mode(&self) -> Result<()> {
        if self.scope.product == Product::Perpetual {
            let actual = self.read_query(get("/fapi/v1/positionSide/dual"))?.bool_field("dualSidePosition")?;
            if actual != self.scope.perp_hedge_mode {
                return Err(invalid("USD-M account position mode differs from approved lane"));
            }
        }
        Ok(())
    }

}

fn spot_identity(snapshot: &Json) -> Result<String> {
    let scope = snapshot.int_field("uid")?;
    if scope <= 0 || snapshot.str_field("accountType")? != "SPOT" {
        return Err(invalid("unsupported Binance Spot account"));
    }
    Ok(scope.to_string())
}

pub(super) fn account_identity(
    product: Product,
    mut query: impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<String> {
        match product {
            Product::Spot => {
                let snapshot = query(get("/api/v3/account"))?;
                let scope = spot_identity(&snapshot)?;
                let rows = balance_rows(&snapshot, "balances")?;
                balances(rows, &["free", "locked"])?;
                if rows.iter().any(|row| {
                    cash(row, "free").is_ok_and(|v| v.is_negative())
                        || cash(row, "locked").is_ok_and(|v| v.is_negative())
                }) {
                    return Err(invalid("negative Spot balance snapshot"));
                }
                Ok(scope)
            }
            Product::Perpetual => {
                let snapshot = query(get("/fapi/v3/balance"))?;
                let rows = snapshot
                    .as_array()
                    .ok_or_else(|| invalid("unresolved USD-M account alias"))?;
                let alias = rows
                    .first()
                    .ok_or_else(|| invalid("unresolved USD-M account alias"))?
                    .str_field("accountAlias")?;
                if rows
                    .iter()
                    .any(|row| row.str_field("accountAlias") != Ok(alias))
                {
                    return Err(invalid("conflicting USD-M account alias"));
                }
                balances(
                    rows,
                    &[
                        "balance",
                        "availableBalance",
                        "crossWalletBalance",
                        "crossUnPnl",
                    ],
                )?;
                query(get("/fapi/v1/positionSide/dual"))?.bool_field("dualSidePosition")?;
                let margin_mode = query(get("/fapi/v1/multiAssetsMargin"))?;
                if margin_mode.bool_field("multiAssetsMargin")? {
                    return Err(invalid("unsupported USD-M multi-assets margin mode"));
                }
                Ok(alias.to_owned())
            }
            Product::PredictionClaim => Err(invalid("unsupported Binance product")),
        }
}

// This is a read-only projection. Preserve venue decimal strings without
// converting them to the ledger's bounded fixed-point representation.
fn account_row(row: &Json, labels: &[&'static str], numbers: &[&'static str], signed: bool) -> std::result::Result<Json, (&'static str, &'static str)> {
    let mut output = Json::object();
    for &field in labels.iter().chain(numbers) {
        let value = row.get(field).ok_or((field, "MISSING"))?
            .as_str().ok_or((field, "EXPECTED_STRING"))?;
        if labels.contains(&field) {
            if value.trim().is_empty() || value.chars().any(char::is_control) {
                return Err((field, "INVALID_LABEL"));
            }
        } else {
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let decimal = if signed { value.strip_prefix('-').unwrap_or(value) } else { value };
            let valid = match decimal.split_once('.') {
                Some((whole, fraction)) => digits(whole) && digits(fraction),
                None => digits(decimal),
            };
            if !valid { return Err((field, "INVALID_DECIMAL")); }
        }
        output = output.set(field, Json::str(value));
    }
    Ok(output)
}

fn account_rows(snapshot: &Result<Json>, nested: bool, labels: &[&'static str], numbers: &[&'static str], signed: bool) -> Json {
    use crate::credentials::{read_observed, read_unavailable};
    let data = match snapshot { Ok(data) => data, Err(e) => return read_unavailable(&e.to_string()) };
    let list = if nested { match data.get("balances") { Some(list) => list, None => return read_unavailable("balances: MISSING") } } else { data };
    let Some(rows) = list.as_array() else { return read_unavailable("EXPECTED_ARRAY"); };
    let mut values = Vec::new();
    let mut errors = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        match account_row(row, labels, numbers, signed) {
            Ok(value) => values.push(value),
            Err((field, reason)) => errors.push(Json::object().set("row_index", Json::int(i as i64))
                .set("field", Json::str(field)).set("reason", Json::str(reason))),
        }
    }
    if errors.is_empty() { return read_observed(Json::array(values)); }
    let receipt = if values.is_empty() { read_unavailable("NO_VALID_ROWS") } else {
        Json::object().set("status", Json::str("PARTIAL")).set("data", Json::array(values))
    };
    receipt.set("total_rows", Json::int(rows.len() as i64)).set("errors", Json::array(errors))
}

fn spot_balances(snapshot: &Result<Json>) -> Json {
    account_rows(snapshot, true, &["asset"], &["free", "locked"], false)
}

#[test]
fn spot_read_preserves_venue_precision_and_identifies_invalid_rows() {
    let snapshot = Json::parse(r#"{"balances":[{"asset":"测试币","free":"0.000000000123","locked":"0"},{"asset":"BTC","free":"1"}]}"#);
    let result = spot_balances(&snapshot);
    assert_eq!(result.str_field("status"), Ok("PARTIAL"));
    let rows = result.get("data").unwrap().as_array().unwrap();
    assert_eq!(rows[0].str_field("free"), Ok("0.000000000123"));
    let errors = result.get("errors").unwrap().as_array().unwrap();
    assert_eq!(errors[0].int_field("row_index"), Ok(1));
    assert_eq!(errors[0].str_field("field"), Ok("locked"));
    assert_eq!(spot_balances(&Json::parse("{}")).str_field("reason"), Ok("balances: MISSING"));
}

#[test]
fn usdm_partial_rows_keep_signed_positions_and_valid_balances() {
    let result = account_snapshot(Product::Perpetual, |spec| match spec.path {
        "/fapi/v3/positionRisk" => Json::parse(r#"[{"symbol":"BTCUSDT","positionSide":"SHORT","positionAmt":"-0.000000000123","entryPrice":"1","markPrice":"1","unRealizedProfit":"-0.01"},{}]"#),
        "/fapi/v3/balance" => Json::parse(r#"[{"asset":"USDT","accountAlias":"test","balance":"2.00000000001","availableBalance":"2","crossWalletBalance":"2","crossUnPnl":"-0.1"},{"asset":"ETH"}]"#),
        _ => Err(invalid("mode unavailable")),
    });
    for (section, field) in [("balances", "balance"), ("positions", "symbol")] {
        let receipt = result.get(section).unwrap();
        assert_eq!(receipt.str_field("status"), Ok("PARTIAL"));
        assert_eq!(receipt.get("errors").unwrap().as_array().unwrap()[0].str_field("field"), Ok(field));
    }
    assert!(result.canonical_string().contains("-0.000000000123"));
    assert!(result.canonical_string().contains("2.00000000001"));
}

fn read_stage(snapshot: &Result<Json>, project: impl FnOnce(&Json) -> Result<Json>) -> Json {
    match snapshot {
        Err(e) => crate::credentials::read_unavailable(&e.to_string()),
        Ok(data) => match project(data) {
            Ok(projected) => crate::credentials::read_observed(projected),
            Err(_) => crate::credentials::read_unavailable("VENUE_FIELD_MISSING_OR_INVALID"),
        }
    }
}

pub(super) fn account_snapshot(product: Product, mut query: impl FnMut(RequestSpec) -> Result<Json>) -> Json {
    use crate::credentials::{read_observed, read_unavailable};
    if product == Product::Spot {
        let account = query(get("/api/v3/account"));
        return Json::object()
            .set("identity", read_stage(&account, |data| {
                let uid = data.int_field("uid")?;
                if uid <= 0 { return Err(invalid("missing Spot UID")); }
                Ok(Json::str(uid.to_string()))
            }))
            .set("balances", spot_balances(&account))
            .set("positions", read_unavailable("SPOT_ASSET_HOLDINGS_REPORTED_AS_BALANCES"))
            .set("account_type", read_stage(&account, |data| {
                let account_type = data.str_field("accountType")?;
                if !matches!(account_type, "SPOT" | "MARGIN") {
                    return Err(invalid("unsupported Spot account type"));
                }
                Ok(Json::str(account_type))
            }))
            .set("venue_can_trade", read_stage(&account, |data| Ok(Json::Bool(data.bool_field("canTrade")?))));
    }
    let balance = query(get("/fapi/v3/balance"));
    let position = query(get("/fapi/v3/positionRisk"));
    let position_mode = query(get("/fapi/v1/positionSide/dual"));
    let margin_mode = query(get("/fapi/v1/multiAssetsMargin"));
    Json::object()
        .set("identity", read_stage(&balance, |data| {
            let rows = data.as_array().ok_or_else(|| invalid("missing USD-M balance rows"))?;
            let alias = rows.first().ok_or_else(|| invalid("missing USD-M account alias"))?.str_field("accountAlias")?;
            if alias.is_empty() || alias.len() > 64 || !alias.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || rows.iter().any(|row| row.str_field("accountAlias") != Ok(alias))
            {
                return Err(invalid("inconsistent USD-M alias"));
            }
            Ok(Json::str(alias))
        }))
        .set("balances", account_rows(&balance, false, &["asset"], &["balance", "availableBalance", "crossWalletBalance", "crossUnPnl"], true))
        .set("positions", account_rows(&position, false, &["symbol", "positionSide"], &["positionAmt", "entryPrice", "markPrice", "unRealizedProfit"], true))
        .set("position_mode", read_stage(&position_mode, |data| Ok(Json::str(
            if data.bool_field("dualSidePosition")? { "HEDGE" } else { "ONE_WAY" }
        ))))
        .set("margin_mode", read_stage(&margin_mode, |data| Ok(Json::str(
            if data.bool_field("multiAssetsMargin")? { "MULTI_ASSET" } else { "SINGLE_ASSET" }
        ))))
        .set("account_type", read_observed(Json::str("USD_M")))
}

/// Compare the opening account before its first sender can be installed. Never
/// perform this bootstrap over a recovered Core whose outstanding orders still exist.
pub(super) fn verify_opening(
    product: Product, opening: &[(String, Cash)], mut query: impl FnMut(RequestSpec) -> Result<Json>,
) -> Result<()> {
    let mut actual = BTreeMap::new();
    let path = match product {
        Product::Spot => {
            let snapshot = query(get("/api/v3/account"))?;
            if !snapshot.bool_field("canTrade")? { return Err(invalid("Spot account trading disabled")); }
            let rows = balance_rows(&snapshot,"balances")?;
            balances(rows, &["free","locked"])?;
            for row in rows {
                if cash(row,"locked")? != Cash::ZERO { return Err(invalid("existing Spot locks require account reconciliation")); }
                actual.insert(row.str_field("asset")?.to_owned(), cash(row,"free")?);
            }
            "/api/v3/openOrders"
        }
        Product::Perpetual => {
            let snapshot = query(get("/fapi/v3/balance"))?;
            let rows = snapshot.as_array().ok_or_else(||invalid("invalid USD-M balance response"))?;
            balances(rows, &["balance","availableBalance","crossWalletBalance","crossUnPnl"])?;
            for row in rows {
                let total = cash(row,"balance")?;
                if total != cash(row,"availableBalance")? || total != cash(row,"crossWalletBalance")? || cash(row,"crossUnPnl")? != Cash::ZERO {
                    return Err(invalid("existing margin liability requires reconciliation"));
                }
                actual.insert(row.str_field("asset")?.to_owned(), total);
            }
            let positions = query(get("/fapi/v3/positionRisk"))?;
            if !positions.as_array().is_some_and(Vec::is_empty) { return Err(invalid("existing derivatives positions require reconciliation")); }
            let algo = query(get("/fapi/v1/openAlgoOrders"))?;
            if !algo.as_array().is_some_and(Vec::is_empty) { return Err(invalid("existing derivatives conditional orders require reconciliation")); }
            "/fapi/v1/openOrders"
        }
        _ => return Err(invalid("unsupported opening account")),
    };
    let orders = query(get(path))?;
    if !orders.as_array().is_some_and(Vec::is_empty) { return Err(invalid("existing exchange orders require reconciliation")); }
    actual.retain(|_, value| *value != Cash::ZERO);
    let expected: BTreeMap<_,_> = opening.iter().filter(|(_,v)| *v != Cash::ZERO).cloned().collect();
    if actual != expected { return Err(invalid("configured opening balances differ from exchange account")); }
    Ok(())
}

fn verify_margin_brackets(
    rows: &[Json],
    range: Cash,
    economic: myrmeon_core::perp::PerpMarginParams,
) -> Result<()> {
    use myrmeon_core::fixed::SCALE;
    let incomplete = || invalid("USD-M margin brackets do not cover authorized range");
    if rows.is_empty() {
        return Err(incomplete());
    }
    let mut intervals = Vec::new();
    for row in rows {
        let num = |key| -> Result<Cash> {
            let v = row.get(key).ok_or_else(|| invalid("missing margin tier"))?;
            Cash::parse(&v.as_str().map(str::to_owned).unwrap_or_else(|| v.canonical_string()))
        };
        let floor = num("notionalFloor")?;
        if range.is_positive() && floor >= range {
            continue;
        }
        let cap = num("notionalCap")?;
        if floor.is_negative() || cap <= floor {
            return Err(incomplete());
        }
        intervals.push((floor, cap));
        let maintenance = num("maintMarginRatio")?;
        if maintenance.is_negative()
            || maintenance.raw() > i128::from(economic.maintenance_margin_bps.raw()) * (SCALE / 10_000)
            || i128::from(row.int_field("initialLeverage")?) * i128::from(economic.initial_margin_bps.raw()) < 10_000
        {
            return Err(invalid("USD-M bracket exceeds authorized margin model"));
        }
    }
    // A high last cap alone cannot prove coverage below it.
    intervals.sort_unstable();
    let mut covered = Cash::ZERO;
    for (floor, cap) in intervals {
        if floor > covered {
            return Err(incomplete());
        }
        covered = covered.max(cap);
    }
    if covered < range {
        return Err(incomplete());
    }
    Ok(())
}

#[test]
fn t16_margin_brackets_must_cover_the_authorized_range() {
    let row = |floor, cap| Json::object()
        .set("notionalFloor", Json::int(floor))
        .set("notionalCap", Json::int(cap))
        .set("maintMarginRatio", Json::str("0.05"))
        .set("initialLeverage", Json::int(10));
    let check = |rows: &[Json], cap| {
        verify_margin_brackets(rows, Cash::parse(cap).unwrap(), Default::default())
    };
    for cap in ["0", "100"] {
        assert!(check(&[row(0, 100).set("maintMarginRatio", Json::str("-0.01"))], cap).is_err());
        assert!(check(&[row(1, 100)], cap).is_err());
        assert!(check(&[row(0, 0)], cap).is_err());
        assert!(check(&[row(0, 100)], cap).is_ok());
    }
    assert!(check(&[], "0").is_err());
    assert!(check(&[], "100").is_err());
    assert!(check(&[row(0, 100)], "100.00000001").is_err());
    assert!(check(&[row(0, 49), row(50, 100)], "100").is_err());
    assert!(check(&[row(50, 100), row(0, 50)], "100").is_ok());
    let expensive = row(100, 200).set("initialLeverage", Json::int(9));
    assert!(check(&[row(0, 100), expensive.clone()], "100").is_ok());
    assert!(check(&[row(0, 100), expensive.clone()], "101").is_err());
    assert!(check(&[row(0, 100), expensive], "0").is_err());
}

fn symbol_query(path: &'static str, symbol: &str) -> RequestSpec {
    RequestSpec { method: Method::GET, path, fields: vec![("symbol", symbol.to_owned())] }
}

fn spot_commission(fees: &Json, role: &str, side: &str) -> Result<Cash> {
    let mut rate = Cash::ZERO;
    for kind in ["standardCommission", "specialCommission", "taxCommission"] {
        let schedule = fees.get(kind).ok_or_else(|| invalid("missing symbol commission"))?;
        rate = rate.checked_add(cash(schedule, role)?)?.checked_add(cash(schedule, side)?)?;
    }
    Ok(rate)
}

pub(super) fn verified_fee_bps(product: Product, scope: &str, symbol: &str,
    mut query: impl FnMut(RequestSpec) -> Result<Json>) -> Result<i64> {
    use myrmeon_core::fixed::SCALE;
    let stage = |err: EconError, name: &'static str| match &err {
        EconError::InvalidInput(msg) if msg.starts_with("Binance account read refused: GET ") => err,
        _ => invalid(name),
    };
    let observed = if product == Product::Spot {
        query(get("/api/v3/account")).and_then(|row| spot_identity(&row))
    } else {
        account_identity(product, &mut query)
    };
    if observed.map_err(|e| stage(e, "BINANCE_FEE_IDENTITY_UNAVAILABLE"))? != scope {
        return Err(invalid("BINANCE_IDENTITY_MISMATCH"));
    }
    let path = match product {
        Product::Spot => "/api/v3/account/commission",
        Product::Perpetual => "/fapi/v1/commissionRate",
        Product::PredictionClaim => return Err(invalid("unsupported Binance product")),
    };
    let fees = query(symbol_query(path, symbol)).map_err(|e| stage(e, "BINANCE_FEE_QUERY_UNAVAILABLE"))?;
    if fees.str_field("symbol")? != symbol {
        return Err(invalid("BINANCE_COMMISSION_SYMBOL_MISMATCH"));
    }
    let mut ceiling = 0;
    let mut include = |rate: Cash, taker: bool| -> Result<()> {
        if (taker && rate.is_negative()) || rate.raw() > SCALE {
            return Err(invalid("BINANCE_COMMISSION_OUT_OF_RANGE"));
        }
        ceiling = ceiling.max(rate.raw());
        Ok(())
    };
    if product == Product::Spot {
        for role in ["maker", "taker"] {
            for side in ["buyer", "seller"] {
                include(spot_commission(&fees, role, side).map_err(|_| invalid("BINANCE_FEE_FORMAT"))?, role == "taker")?;
            }
        }
    } else {
        include(cash(&fees, "makerCommissionRate")?, false)?;
        include(cash(&fees, "takerCommissionRate")?, true)?;
        if fees.get("rpiCommissionRate").is_some() {
            include(cash(&fees, "rpiCommissionRate")?, false)?;
        }
    }
    let unit = SCALE / 10_000;
    Ok(((ceiling + unit - 1) / unit) as i64)
}

pub(super) fn risk_settings(client: &Client, config: &crate::service::ServiceConfig, rules_map:&mut std::collections::BTreeMap<InstrumentId,super::TradingRules>) -> Result<()> {
    use myrmeon_core::fixed::SCALE;
    let bound = i128::from(config.fee_bps.raw()) * (SCALE / 10_000);
    for symbol in rules_map.keys().cloned().collect::<Vec<_>>().iter() {
        match config.product {
            Product::Spot => {
                let fees = client.read_query(symbol_query("/api/v3/account/commission",symbol.as_str()))?;
                if fees.str_field("symbol")? != symbol.as_str() { return Err(invalid("Spot commission symbol mismatch")); }
                let mut maker_fee_supported = true;
                for side in ["buyer", "seller"] {
                    for role in ["maker", "taker"] {
                        let rate = spot_commission(&fees, role, side)?;
                        let supported = !rate.is_negative() && rate.raw() <= bound;
                        if role == "maker" {
                            maker_fee_supported &= supported;
                        } else if !supported {
                            return Err(invalid("venue taker commission is outside Spot fee accounting"));
                        }
                    }
                }
                rules_map.get_mut(symbol).ok_or_else(|| invalid("missing Spot symbol rules"))?
                    .maker_fee_supported = maker_fee_supported;
            }
            Product::Perpetual => {
                let fees = client.read_query(symbol_query("/fapi/v1/commissionRate",symbol.as_str()))?;
                if fees.str_field("symbol")? != symbol.as_str() {
                    return Err(invalid("USD-M commission symbol mismatch"));
                }
                let supported = |role| cash(&fees, role).is_ok_and(|rate| !rate.is_negative() && rate.raw() <= bound);
                if !supported("takerCommissionRate") {
                    return Err(invalid("venue taker commission is outside USD-M fee accounting"));
                }
                let rules = rules_map.get_mut(symbol).ok_or_else(|| invalid("missing USD-M symbol rules"))?;
                rules.maker_fee_supported = supported("makerCommissionRate");
                rules.rpi_fee_supported = supported("rpiCommissionRate");
                let settings = client.read_query(symbol_query("/fapi/v1/symbolConfig",symbol.as_str()))?;
                let row = settings.as_array().and_then(|xs|xs.iter().find(|x|x.str_field("symbol")==Ok(symbol.as_str())))
                    .ok_or_else(||invalid("missing USD-M symbol configuration"))?;
                let economic = config.perp_margin;
                let leverage = i128::from(row.int_field("leverage")?);
                if row.str_field("marginType")? != "CROSSED" || leverage * i128::from(economic.initial_margin_bps.raw()) < 10_000 {
                    return Err(invalid("venue margin mode or leverage incompatible with authorized margin"));
                }
                let tiers = client.read_query(symbol_query("/fapi/v1/leverageBracket",symbol.as_str()))?;
                let tier = tiers.as_array().and_then(|xs|xs.iter().find(|x|x.str_field("symbol")==Ok(symbol.as_str())))
                    .ok_or_else(||invalid("missing USD-M margin brackets"))?;
                verify_margin_brackets(balance_rows(tier, "brackets")?, config.limits.max_position_notional, economic)?;
            }
            _ => return Err(invalid("unsupported Binance account")),
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum CapitalWalletEvidenceError {
    Unavailable { reason: &'static str, retry_after: Option<Duration> },
    Contradiction(&'static str),
}

impl CapitalWalletEvidenceError {
    fn unavailable(reason: &'static str) -> Self {
        Self::Unavailable { reason, retry_after: None }
    }

    fn response(response: &super::Response) -> Self {
        if matches!(response.status, 418 | 429) {
            Self::Unavailable { reason: "CAPITAL_USDM_MODE_RATE_LIMITED",
                retry_after: Some(response.retry_after.unwrap_or(Duration::from_secs(60))) }
        } else {
            Self::unavailable("CAPITAL_USDM_MODE_OBSERVATION_UNAVAILABLE")
        }
    }
}

type WalletProof<T> = std::result::Result<T, CapitalWalletEvidenceError>;

fn verify_standard_usdm_wallet(client: &Client) -> WalletProof<()> {
    // Portfolio Margin Pro still accepts standard futures orders. The dedicated signed
    // account-mode query is required to exclude its cross-wallet liability.
    let http = match &client.portfolio_http {
        Some(http) => http,
        None if matches!(client.http.target, super::wire::Target::Controlled(_)) => &client.http,
        None => return Err(CapitalWalletEvidenceError::unavailable("CAPITAL_USDM_PORTFOLIO_SOURCE_MISSING")),
    };
    let response = client.start_on(http, &get("/sapi/v1/portfolio/account"), None)
        .and_then(super::Pending::read)
        .map_err(|_| CapitalWalletEvidenceError::unavailable("CAPITAL_USDM_MODE_OBSERVATION_UNAVAILABLE"))?;
    if matches!(response.status, 200 | 400) && response.body.int_field("code") == Ok(-21001) {
        return Ok(());
    }
    if (200..300).contains(&response.status)
        && response.body.str_field("accountStatus").is_ok()
        && (response.body.config_str("uniMMR").ok().flatten().is_some()
            || response.body.config_str("accountEquity").ok().flatten().is_some())
    {
        return Err(CapitalWalletEvidenceError::Contradiction("CAPITAL_USDM_PORTFOLIO_MARGIN_ENABLED"));
    }
    Err(CapitalWalletEvidenceError::response(&response))
}

pub(super) fn capital_funding_window(client: &Client, primary: &str, from: u64, through: u64) -> Result<Json> {
    let instrument = client.scope.instruments.iter().find(|i| i.as_str()==primary).ok_or_else(|| invalid("USD-M funding instrument unavailable"))?;
    let asset = client.scope.quote.as_str();
    let account = client.credential.as_ref().ok_or_else(|| invalid("USD-M funding account unavailable"))?;
    // Funding observation must not change the order transport's retry state.
    let read = |request: RequestSpec| -> Result<Json> {
        let response = client.start_on(&client.http, &request, None).and_then(super::Pending::read)
            .map_err(|_| invalid("USD-M funding query transport unavailable"))?;
        if !(200..300).contains(&response.status) { return Err(invalid("USD-M funding query declined")); }
        Ok(response.body)
    };
    let snapshot = || -> Result<(Cash, bool)> {
        let wallet = read(get("/fapi/v3/balance"))?;
        let wallet = wallet.as_array().ok_or_else(|| invalid("USD-M funding wallet snapshot"))?;
        balances(wallet, &["balance", "crossWalletBalance", "crossUnPnl"])?;
        for row in wallet { account.require_scope(row.str_field("accountAlias")?)?; }
        let quote = wallet.iter().find(|row| row.str_field("asset") == Ok(asset))
            .ok_or_else(|| invalid("USD-M funding quote balance unavailable"))?;
        let balance = cash(quote, "balance")?;
        let positions = read(get("/fapi/v3/positionRisk"))?;
        let positions = positions.as_array().ok_or_else(|| invalid("USD-M funding position snapshot"))?;
        let mut flat = positions.iter().all(|row| cash(row, "positionAmt") == Ok(Cash::ZERO))
            && cash(quote, "crossWalletBalance")? == balance && cash(quote, "crossUnPnl")?.is_zero();
        for path in ["/fapi/v1/openOrders", "/fapi/v1/openAlgoOrders"] {
            flat &= read(get(path))?.as_array().is_some_and(Vec::is_empty);
        }
        Ok((balance, flat))
    };
    let before = snapshot()?;
    let mut facts = BTreeMap::<u64, Json>::new();
    const LIMIT: usize = 100;
    for page in 1..=11 {
        let response = read(RequestSpec { method: Method::GET, path: "/fapi/v1/income",
            fields: vec![("incomeType", "FUNDING_FEE".into()), ("startTime", from.to_string()),
                ("endTime", through.to_string()), ("limit", LIMIT.to_string()), ("page", page.to_string())] })?;
        let income = response.as_array().filter(|rows| rows.len() <= LIMIT)
            .ok_or_else(|| invalid("invalid USD-M funding income page"))?;
        let seen_before = facts.len();
        for row in income {
            if row.str_field("incomeType")? != "FUNDING_FEE" || row.str_field("asset")? != asset
                || !client.scope.includes(&InstrumentId::new(row.str_field("symbol")?)?) {
                return Err(invalid("USD-M funding income is outside reviewed margin books"));
            }
            let id = row.uint_field::<u64>("tranId")?;
            let time = row.uint_field::<u64>("time")?;
            let at = i64::try_from(time).ok().and_then(|ms| ms.checked_mul(1_000_000))
                .filter(|_| (from..=through).contains(&time) && id > 0)
                .ok_or_else(|| invalid("USD-M funding income outside the requested cutoff"))?;
            let fact = Json::object().set("kind", Json::str("FUNDING"))
                .set("id", Json::str(id.to_string())).set("at_ns", Json::int(at))
                .set("instrument", Json::str(row.str_field("symbol")?)).set("asset", Json::str(asset))
                .set("amount", Json::str(cash(row, "income")?.to_canonical()));
            if facts.insert(id, fact.clone()).is_some_and(|old| old != fact) {
                return Err(invalid("conflicting USD-M funding transaction ID"));
            }
        }
        if income.len() < LIMIT {
            let after = snapshot()?;
            let mut facts: Vec<_> = facts.into_iter().collect();
            facts.sort_by_key(|(id, row)| (row.int_field("at_ns").unwrap_or_default(), *id));
            return Ok(Json::object().set("account", Json::str(client.scope.account.as_str()))
                .set("instrument", Json::str(instrument.as_str())).set("asset", Json::str(asset))
                .set("from_ms", Json::int(from as i64)).set("through_ms", Json::int(through as i64))
                .set("wallet", Json::str(after.0.to_canonical()))
                .set("venue_flat", Json::Bool(before == after && after.1))
                .set("rows", Json::array(facts.into_iter().map(|(_, row)| row).collect())));
        }
        if seen_before == facts.len() || facts.len() > 1000 { break; }
    }
    Err(invalid("USD-M funding income pages lack complete coverage"))
}

pub(super) fn verify_capital_usdm_scope(client: &Client, config: &crate::service::ServiceConfig) -> WalletProof<()> {
    use CapitalWalletEvidenceError::Contradiction;
    let unavailable = CapitalWalletEvidenceError::unavailable;
    if client.scope.product != Product::Perpetual || client.scope.instruments.is_empty() || client.scope.instruments.len()>1 && !config.personal_books() || client.scope.perp_hedge_mode {
        return Err(Contradiction("CAPITAL_USDM_ROUTE_OR_CONFIG_MISMATCH"));
    }
    let credential = client.credential.as_ref()
        .ok_or_else(|| Contradiction("CAPITAL_USDM_CREDENTIAL_UNBOUND"))?;
    let read = |request: RequestSpec| {
        let response = client.start(&request, None).and_then(super::Pending::read)
            .map_err(|_| unavailable("CAPITAL_USDM_MODE_OBSERVATION_UNAVAILABLE"))?;
        if !(200..300).contains(&response.status) {
            return Err(CapitalWalletEvidenceError::response(&response));
        }
        Ok(response.body)
    };
    let flag = |path, key| read(get(path))?.bool_field(key)
        .map_err(|_| unavailable("CAPITAL_USDM_MODE_EVIDENCE_INCOMPLETE"));
    // An explicit mode disagreement wins immediately when observed.
    verify_standard_usdm_wallet(client)?;
    if flag("/fapi/v1/positionSide/dual", "dualSidePosition")? {
        return Err(Contradiction("CAPITAL_USDM_HEDGE_MODE_ENABLED"));
    }
    if flag("/fapi/v1/multiAssetsMargin", "multiAssetsMargin")? {
        return Err(Contradiction("CAPITAL_USDM_MULTI_ASSET_MODE_ENABLED"));
    }
    if flag("/fapi/v1/feeBurn", "feeBurn")? {
        return Err(Contradiction("CAPITAL_USDM_THIRD_ASSET_FEES_ENABLED"));
    }
    let wallet = read(get("/fapi/v3/balance"))?;
    let rows = wallet.as_array().filter(|rows| !rows.is_empty())
        .ok_or_else(|| unavailable("CAPITAL_USDM_WALLET_EVIDENCE_INCOMPLETE"))?;
    for row in rows {
        let alias = row.str_field("accountAlias")
            .map_err(|_| unavailable("CAPITAL_USDM_WALLET_EVIDENCE_INCOMPLETE"))?;
        credential.require_scope(alias)
            .map_err(|_| Contradiction("CAPITAL_USDM_ACCOUNT_ALIAS_MISMATCH"))?;
    }
    balances(rows, &["balance", "availableBalance", "crossWalletBalance", "crossUnPnl"])
        .map_err(|_| unavailable("CAPITAL_USDM_WALLET_EVIDENCE_INCOMPLETE"))?;
    let mut symbols=client.scope.symbols().map_err(|_| unavailable("SYMBOL_SCOPE_UNAVAILABLE"))?;
    symbols.insert(InstrumentId::new(&config.instrument).map_err(|_|unavailable("INVALID_SYMBOL"))?);
    for symbol in &symbols {
    let settings = read(RequestSpec { method: Method::GET, path: "/fapi/v1/symbolConfig",
        fields: vec![("symbol", symbol.as_str().to_owned())] })?;
    let row = settings.as_array().and_then(|rows| rows.iter().find(|row| row.str_field("symbol") == Ok(symbol.as_str())))
        .ok_or_else(|| unavailable("CAPITAL_USDM_MARGIN_TERMS_UNOBSERVED"))?;
    let auto_margin = row.get("isAutoAddMargin").and_then(|value| value.as_bool().or_else(||
        value.as_str().and_then(|text| text.parse::<bool>().ok())))
        .ok_or_else(|| unavailable("CAPITAL_USDM_MARGIN_TERMS_UNOBSERVED"))?;
    let leverage = i128::from(row.int_field("leverage").map_err(|_| unavailable("CAPITAL_USDM_MARGIN_TERMS_UNOBSERVED"))?);
    let margin = row.str_field("marginType").map_err(|_| unavailable("CAPITAL_USDM_MARGIN_TERMS_UNOBSERVED"))?;
    if margin != "CROSSED" || auto_margin
        || leverage * i128::from(config.perp_margin.initial_margin_bps.raw()) < 10_000 {
        return Err(Contradiction("CAPITAL_USDM_MARGIN_TERMS_MISMATCH"));
    }
    }
    Ok(())
}

#[cfg(test)]
mod opening_tests {
    use super::*;
    #[test]
    fn opening_checks_actual_cash_existing_orders_and_derivatives_positions() {
        let expected = vec![("USDT".into(),Cash::parse("100").unwrap())];
        let spot = |free: &str, locked: &str, orders: Json| verify_opening(Product::Spot,&expected, |req| Ok(match req.path {
            "/api/v3/account" => Json::object().set("canTrade",Json::Bool(true)).set("balances",Json::array(vec![
                Json::object().set("asset",Json::str("USDT")).set("free",Json::str(free)).set("locked",Json::str(locked))])),
            "/api/v3/openOrders" => orders.clone(),
            _ => panic!("unrecognized read"),
        }));
        assert!(spot("100.00000000","0",Json::array(vec![])).is_ok());
        assert!(spot("99","0",Json::array(vec![])).is_err());
        assert!(spot("100","1",Json::array(vec![])).is_err());
        assert!(spot("100","0",Json::array(vec![Json::object()])).is_err());
        let perp = |nonempty: &str| verify_opening(Product::Perpetual,&expected, |req| Ok(match req.path {
            "/fapi/v3/balance" => Json::array(vec![Json::parse(r#"{"asset":"USDT","balance":"100","crossWalletBalance":"100","availableBalance":"100","crossUnPnl":"0"}"#).unwrap()]),
            "/fapi/v3/positionRisk" | "/fapi/v1/openOrders" | "/fapi/v1/openAlgoOrders" => Json::array(if req.path==nonempty {vec![Json::object()]} else {vec![]}),
            _=>panic!("unexpected endpoint"),
        }));
        assert!(perp("").is_ok());
        for path in ["/fapi/v3/positionRisk","/fapi/v1/openOrders","/fapi/v1/openAlgoOrders"] { assert!(perp(path).is_err()); }
    }
}

#[cfg(test)]
mod account_read_tests {
    use super::*;

    #[test]
    fn usd_m_read_preserves_balances_and_hedge_positions_with_missing_alias_and_denied_margin_mode() {
        let read = account_snapshot(Product::Perpetual, |req| match req.path {
            "/fapi/v3/balance" => Json::parse(r#"[{"asset":"USDT","balance":"57.25","availableBalance":"22.10","crossWalletBalance":"57.25","crossUnPnl":"-1.5"}]"#),
            "/fapi/v3/positionRisk" => Json::parse(r#"[{"symbol":"BTCUSDT","positionSide":"SHORT","positionAmt":"-0.001","entryPrice":"50000.01","markPrice":"50001","unRealizedProfit":"0.17"}]"#),
            "/fapi/v1/positionSide/dual" => Json::parse(r#"{"dualSidePosition":true}"#),
            "/fapi/v1/multiAssetsMargin" => Err(invalid("synthetic denied")),
            _ => panic!("unexpected endpoint"),
        });
        assert_eq!(read.get("identity").unwrap().str_field("status"), Ok("UNAVAILABLE"));
        assert_eq!(read.get("margin_mode").unwrap().str_field("status"), Ok("UNAVAILABLE"));
        assert_eq!(read.get("position_mode").unwrap().str_field("data"), Ok("HEDGE"));
        let serialized = read.canonical_string();
        assert!(serialized.contains("57.25"));
        assert!(serialized.contains("-0.001"));
    }

    #[test]
    fn spot_read_distinguishes_zero_from_missing_and_accepts_a_venue_trade_flag_without_using_it() {
        let snapshot = account_snapshot(Product::Spot, |req| {
            assert_eq!(req.path, "/api/v3/account");
            Json::parse(r#"{"uid":12345,"accountType":"SPOT","canTrade":false,"balances":[{"asset":"USDT","free":"0.0000","locked":"3.2100"}]}"#)
        });
        assert_eq!(snapshot.get("identity").unwrap().str_field("data"), Ok("12345"));
        assert_eq!(snapshot.get("venue_can_trade").unwrap().bool_field("data"), Ok(false));
        assert!(snapshot.canonical_string().contains("0.0000"));
        assert_eq!(snapshot.get("positions").unwrap().str_field("status"), Ok("UNAVAILABLE"));
    }
}
