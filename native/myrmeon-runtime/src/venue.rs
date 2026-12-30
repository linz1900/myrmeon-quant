//! Independent simulated venue process. Own book, own ledger, own durable tape.
//! Myrmeon never treats its own economic state as evidence of a venue fill.

use crate::adapter::{VENUE_CANCEL, VENUE_CANCEL_RESULT, VENUE_QUERY, VENUE_QUERY_RESULT};
use crate::jsonutil;
use crate::protocol;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{SpotFeePolicy, VenueReport, VenueReportKind};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{AccountId, AssetId, ClientOrderId, Digest, InstrumentId, Side, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::simulation::{FeeSchedule, MatchFill, SimVenueState, VenueTrade, LIQUIDITY_MODEL};
use myrmeon_core::time::{LogicalTime, TimelineId};
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::durable::DurableLog;
use myrmeon_platform::ipc::{bind, handshake_server, read_frame, set_timeouts, write_frame};
use std::path::{Path, PathBuf};
mod history;
pub(crate) use history::{read_venue_history, venue_history_absent};
pub use history::{read_terminal_witness, VenueTerminalWitness};

#[derive(Debug, Clone)]
pub struct VenueConfig {
    pub spot_instruments: std::collections::BTreeMap<String, (AssetId, Cash)>,
    pub product: myrmeon_core::ids::Product,
    pub bind: String,
    pub token: String,
    pub boot_file: PathBuf,
    pub venue: String,
    pub account: String,
    pub instrument: String,
    pub base: String,
    pub quote: String,
    pub base_liquidity: Cash,
    pub quote_liquidity: Cash,
    pub fee_bps: Bps,
    pub spot_fees: SpotFeePolicy,
    pub tape_path: PathBuf,
    pub ready_file: PathBuf,
    pub timeline: String,
    /// Controlled-venue canary (default 0 = disabled): reject the first N submitted
    /// orders with an explicit `REJECTED` venue report instead of matching them. The
    /// order is still recorded in the venue's `seen_client_orders` (venue knows it), but
    /// no trade/liquidity movement happens. This exists so the transport evidence can
    /// exercise the "exchange rejected after a real send" shape on real binaries.
    pub reject_first_orders: u64,
    /// Fixture-only, default off: after the first fill, stage a separate UNKNOWN
    /// before the next executed order's actual reports in the venue's own sequence.
    pub controlled_unknown_after_first_fill: bool,
    /// Fixture-only, default absent. An isolated probe publishes the exact
    /// client/logical order pair before forwarding that order. Never selects
    /// another order if the designated one fails to execute.
    pub controlled_unknown_target_file: Option<PathBuf>,
}

impl VenueConfig {
    fn execution_binding(&self) -> Json {
        let mut bases = Json::object().set(&self.instrument, Json::str(&self.base));
        for (instrument, (base, _)) in &self.spot_instruments {
            bases = bases.set(instrument, Json::str(base.as_str()));
        }
        Json::object()
            .set("venue", Json::str(&self.venue))
            .set("account", Json::str(&self.account))
            .set("product", Json::str(self.product.as_str()))
            .set("quote", Json::str(&self.quote))
            .set("base_by_instrument", bases)
    }

    pub fn load(path: &Path) -> Result<VenueConfig> {
        let value = jsonutil::load(path)?;
        let product = myrmeon_core::ids::Product::parse(value.config_str("product")?.unwrap_or("SPOT"))?;
        let validate_market = |row: &Json| myrmeon_core::core::validate_instrument_assets(
            value.str_field("venue")?, product, row.str_field("instrument")?, row.str_field("base")?, row.str_field("quote")?,
        );
        validate_market(&value)?;
        let mut spot_instruments = std::collections::BTreeMap::new();
        if let Some(rows) = value.get("spot_instruments") {
            for row in rows
                .as_array()
                .ok_or_else(|| EconError::InvalidInput("spot_instruments array".into()))?
            {
                validate_market(row)?;
                let base = AssetId::new(row.str_field("base")?)?;
                if !matches!(product, myrmeon_core::ids::Product::Spot | myrmeon_core::ids::Product::PredictionClaim)
                    || row.str_field("quote")? != value.str_field("quote")?
                    || base.as_str() == value.str_field("quote")?
                    || base.as_str() == value.str_field("base")?
                    || row.str_field("instrument")? == value.str_field("instrument")?
                    || spot_instruments.values().any(|(asset, _)| asset == &base)
                    || spot_instruments
                        .insert(
                            row.str_field("instrument")?.to_owned(),
                            (base, Cash::parse(row.str_field("base_liquidity")?)?),
                        )
                        .is_some()
                {
                    return Err(EconError::InvalidInput(
                        "invalid spot instrument configuration".into(),
                    ));
                }
            }
        }
        let controlled_unknown_after_first_fill = value.config_bool("controlled_unknown_after_first_fill")?.unwrap_or(false);
        let controlled_unknown_target_file = value.config_str("controlled_unknown_target_file")?.map(PathBuf::from);
        if controlled_unknown_after_first_fill && controlled_unknown_target_file.is_some() {
            return Err(EconError::InvalidInput("controlled UNKNOWN selectors are mutually exclusive".into()));
        }
        if controlled_unknown_target_file.as_ref().is_some_and(|path| path.as_os_str().is_empty()) {
            return Err(EconError::InvalidInput("controlled UNKNOWN target path is empty".into()));
        }
        Ok(VenueConfig {
            spot_instruments,
            product,
            bind: jsonutil::string(&value, "bind")?,
            token: jsonutil::string(&value, "token")?,
            boot_file: PathBuf::from(jsonutil::string(&value, "boot_file")?),
            venue: jsonutil::string(&value, "venue")?,
            account: jsonutil::string(&value, "account")?,
            instrument: jsonutil::string(&value, "instrument")?,
            base: jsonutil::string(&value, "base")?,
            quote: jsonutil::string(&value, "quote")?,
            base_liquidity: Cash::parse(jsonutil::string(&value, "base_liquidity")?.as_str())?,
            quote_liquidity: Cash::parse(jsonutil::string(&value, "quote_liquidity")?.as_str())?,
            fee_bps: Bps::new(jsonutil::int(&value, "fee_bps")?)?,
            spot_fees: myrmeon_core::simulation::simulated_fee_policy(product, &value)?,
            tape_path: PathBuf::from(jsonutil::string(&value, "tape_path")?),
            ready_file: PathBuf::from(jsonutil::string(&value, "ready_file")?),
            timeline: jsonutil::string(&value, "timeline")?,
            reject_first_orders: value.config_integer_in("reject_first_orders", 0, i64::MAX)?.unwrap_or(0) as u64,
            controlled_unknown_after_first_fill,
            controlled_unknown_target_file,
        })
    }
}

fn rebuild_from_tape(config: &VenueConfig, tape: &DurableLog) -> Result<SimVenueState> {
    let mut venue = SimVenueState::new(
        VenueId::new(config.venue.clone())?,
        AccountId::new(config.account.clone())?,
        InstrumentId::new(config.instrument.clone())?,
        AssetId::new(config.base.clone())?,
        AssetId::new(config.quote.clone())?,
        config.base_liquidity,
        config.quote_liquidity,
        FeeSchedule {
            taker_bps: config.fee_bps,
        },
    );
    venue.fee_policy = config.spot_fees.clone();
    let base = AssetId::new(config.base.clone())?;
    let quote = AssetId::new(config.quote.clone())?;
    for (asset, amount) in config.spot_instruments.values() {
        venue.ledger.install_unallocated(asset, *amount)?;
    }
    let mut quote_balance = config.quote_liquidity;
    for record in tape.read_all().map_err(|e| EconError::InvalidInput(e.to_string()))? {
        let trade = &record.payload;
        if trade.get("claim_position_v1").is_some() {
            return Err(EconError::InvalidInput("Polygon position in simulated venue tape".into()));
        }
        let symbol = trade.str_field("instrument").unwrap_or(&config.instrument);
        let asset = if symbol == config.instrument {
            &base
        } else {
            &config
                .spot_instruments
                .get(symbol)
                .ok_or(EconError::NotFound {
                    what: "tape instrument",
                })?
                .0
        };
        let base_balance = venue.ledger.unallocated(asset);
        let side = Side::parse(trade.str_field("side")?)?;
        let qty = Qty::parse(trade.str_field("qty")?)?;
        let price = Price::parse(trade.str_field("price")?)?;
        let fee = Cash::parse(trade.str_field("fee")?)?;
        // An older unqualified row was always quote-denominated. New schedules
        // apply to future executions and never reprice a persisted fee.
        let fee_asset = match trade.get("fee_asset") {
            None => quote.clone(),
            Some(_) => AssetId::new(trade.str_field("fee_asset")?)?,
        };
        if config.product != myrmeon_core::ids::Product::Spot && fee_asset != quote {
            return Err(EconError::InvalidInput("unsupported simulated product fee currency in tape".into()));
        }
        let client = trade.str_field("client_order_id")?.to_string();
        let venue_order = trade.str_field("venue_order_id")?.to_string();
        history::observe_order_id(&mut venue, &venue_order)?;
        let gross_quote=trade.get("gross_quote").map(|_|Cash::parse(trade.str_field("gross_quote")?)).transpose()?;
        let notional=match gross_quote {Some(n)=>n,None=>price.mul_qty_floor(qty)?};
        let fill = MatchFill { qty, price, principal: notional, fee };
        let (base_balance, updated_quote) = venue.balances_after_fill(asset, side, &fill, &fee_asset, base_balance, quote_balance)?;
        quote_balance = updated_quote;
        venue.ledger.install_unallocated(asset, base_balance)?;
        venue
            .seen_client_orders
            .insert(client.clone(), venue_order.clone());
        venue.trades.push(VenueTrade {
            claim_position: None,
            gross_quote,
            instrument: Some(InstrumentId::new(symbol)?),
            fee_asset: Some(fee_asset),
            venue_order_id: venue_order,
            client_order_id: client,
            native_trade_id: trade.str_field("native_trade_id")?.to_string(),
            side,
            qty,
            price,
            fee,
            at_ns: trade.int_field("at_ns")?,
        });
        venue.next_trade_id = venue.next_trade_id.max(
            venue.trades.len() as u64 + 1,
        );
    }
    venue.ledger.install_unallocated(&quote, quote_balance)?;
    venue.next_order_id = venue.next_order_id.max(venue.seen_client_orders.len() as u64 + 1);
    Ok(venue)
}

/// A missing arm file means the probe has not selected its order yet. A bad
/// file is a fixture error, not permission to choose a different order. This
/// is only called when the controlled SimVenue option is explicitly enabled.
fn controlled_unknown_target_matches(path: &Path, account: &str, order: &Json) -> Result<bool> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(EconError::InvalidInput(format!("controlled UNKNOWN target read: {err}"))),
    };
    let target = Json::parse(&text)?;
    if target.str_field("schema")? != "myrmeon-controlled-unknown-target/1"
        || target.str_field("account")? != account
    {
        return Err(EconError::InvalidInput("controlled UNKNOWN target identity mismatch".into()));
    }
    let client = target.str_field("client_order_id")?;
    let logical = target.str_field("logical_order_id")?;
    if client.is_empty() || logical.is_empty() {
        return Err(EconError::InvalidInput("empty controlled UNKNOWN target order identity".into()));
    }
    Ok(order.str_field("client_order_id")? == client
        && order.str_field("logical_order_id")? == logical)
}

/// Stage the entire delivery pair before the first socket write. A disconnect
/// during UNKNOWN delivery must not lose the actual fill from the resume prefix.
fn stage_reports(sequenced: bool, high: &mut i64, outstanding: &mut std::collections::VecDeque<Json>,
                 unknown: Option<&VenueReport>, reports: &[VenueReport]) -> (Option<Json>, Json) {
    let mut stage = |reports: &[VenueReport]| {
        let mut frame = protocol::venue_reports(reports);
        if sequenced {
            *high = high.checked_add(1).expect("report sequence exhausted");
            frame = frame.set("report_sequence", Json::int(*high));
            outstanding.push_back(frame.clone());
        }
        frame
    };
    let prefix = unknown.map(|report| stage(std::slice::from_ref(report)));
    let actual = stage(reports);
    (prefix, actual)
}

pub fn run(config_path: &Path) -> Result<()> {
    let config = VenueConfig::load(config_path)?;
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    let partial = config_path.with_file_name("fixture-partial").is_file()
        && std::fs::read_to_string(config_path.with_file_name("fixture-cut")).as_deref().ok() == Some("shared-inflight")
        && config.bind.parse::<std::net::SocketAddr>().is_ok_and(|addr| addr.ip().is_loopback())
        && config.product == myrmeon_core::ids::Product::Spot
        && config.spot_instruments.is_empty()
        && config.spot_fees == SpotFeePolicy::Quote
        && config.fee_bps.raw() == if config_path.with_file_name("fixture-fee-confirmation").is_file() {
            10
        } else {
            0
        };
    let boot = boot_namespace(&config.boot_file)
        .map_err(|e| EconError::InvalidInput(format!("boot: {e}")))?;
    let mut tape = DurableLog::open_single_writer(&config.tape_path)
        .map_err(|e| EconError::InvalidInput(format!("tape: {e}")))?;
    let mut venue = rebuild_from_tape(&config, &tape)?;
    let mut market_history = history::MarketHistory::open(&config, &tape, &mut venue)?;
    let mut position = Cash::ZERO;
    if config.product == myrmeon_core::ids::Product::Perpetual {
        for t in &venue.trades {
            position = if t.side == Side::Buy {
                position.checked_add(Cash::from(t.qty))?
            } else {
                position.checked_sub(Cash::from(t.qty))?
            };
        }
    }
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce).map_err(|_| EconError::InvalidInput("venue instance entropy unavailable".into()))?;
    let instance = myrmeon_core::sha256::hex(&nonce);
    let fee_schedule = config.spot_fees.add_to(Json::object().set("taker_bps", Json::int(config.fee_bps.raw())));
    let execution_binding = config.execution_binding();
    let timeline = TimelineId::new(config.timeline.clone())?;
    let listener = bind(&config.bind)
        .map_err(|e| EconError::InvalidInput(format!("bind venue: {e}")))?;
    let ready = Json::object()
        .set("status", Json::str("READY"))
        .set("venue_instance", Json::str(&instance))
        .set("liquidity_model", Json::str(LIQUIDITY_MODEL))
        .set("fee_schedule", fee_schedule.clone())
        .set("execution_binding", execution_binding.clone())
        .set("legacy_trades_without_market_history", Json::int(market_history.legacy_trade_prefix() as i64))
        .set("bind", Json::str(listener.local_addr().map(|a| a.to_string()).unwrap_or_default()))
        .set("pid", Json::int(std::process::id() as i64))
        .set("restored_trades", Json::int(venue.trades.len() as i64))
        .set(
            "reject_first_orders",
            Json::int(config.reject_first_orders as i64),
        );
    let ready = if config.controlled_unknown_after_first_fill {
        ready.set("controlled_unknown_after_first_fill", Json::Bool(true))
    } else { ready };
    let ready = if config.controlled_unknown_target_file.is_some() {
        ready.set("controlled_unknown_target_file_enabled", Json::Bool(true))
    } else { ready };
    let _ = jsonutil::save(&config.ready_file, &ready);
    // A running Service acknowledges its report prefix on subsequent outgoing frames.
    // Only unacknowledged replies are retained. A fresh Service restores via Journal
    // and the independent venue tapes instead of inheriting another writer session.
    let mut stream_owner = String::new();
    let mut report_high = 0i64;
    let mut market_high = 0i64;
    let mut acknowledged = 0i64;
    let mut outstanding = std::collections::VecDeque::<Json>::new();
    let mut rejected_orders = 0u64;
    let mut controlled_unknown_fired = false;
    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else { continue };
        if set_timeouts(&stream, 60_000, 60_000).is_err() {
            continue;
        }
        let Ok(hello) = handshake_server(&mut stream, &config.token, &boot) else { continue };
        let session = hello.str_field("logical_session").unwrap_or("");
        let resume = session.strip_prefix("report-stream/").and_then(|v| v.split_once('/'));
        let mut sequenced = false;
        if let Some((owner, cursor)) = resume {
            if owner.is_empty() { continue; }
            if cursor == "new" {
                stream_owner = owner.to_owned();
                acknowledged = 0;
                report_high = 0;
                market_high = 0;
                outstanding.clear();
            } else {
                let Ok(cursor) = cursor.parse::<i64>() else { continue };
                if owner != stream_owner || !(acknowledged..=report_high).contains(&cursor) {
                    let _ = write_frame(&mut stream, &protocol::error_message("REPORT_STREAM_MISMATCH", ""));
                    continue;
                }
                outstanding.drain(..(cursor - acknowledged) as usize);
                acknowledged = cursor;
            }
            sequenced = true;
        }
        let welcome = protocol::message(protocol::WELCOME)
            .set("role", Json::str("VENUE"))
            .set("report_stream", if sequenced { Json::str(&stream_owner) } else { Json::Null })
            .set("report_high", Json::int(report_high))
            .set("market_high", Json::int(market_high))
            .set("venue_instance", Json::str(&instance))
            .set("liquidity_model", Json::str(LIQUIDITY_MODEL))
            .set("fee_schedule", fee_schedule.clone())
            .set("execution_binding", execution_binding.clone())
            .set("instrument_frames_v1", Json::Bool(true))
            .set(
                "perp_reduce_ioc_v1",
                Json::Bool(config.product == myrmeon_core::ids::Product::Perpetual),
            )
            .set("pid", Json::int(std::process::id() as i64));
        if write_frame(&mut stream, &welcome).is_err() {
            continue;
        }
        if sequenced && outstanding.iter().any(|reply| write_frame(&mut stream, reply).is_err()) {
            continue;
        }
        loop {
            // A quiet authenticated lane is healthy. Keep the existing timeout once a
            // frame starts, so a truncated length/body cannot occupy the listener forever.
            let mut first = [0u8; 1];
            loop {
                match stream.peek(&mut first) {
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => continue,
                    _ => break,
                }
            }
            let Ok(mut message) = read_frame(&mut stream) else {
                break;
            };
            if sequenced {
                let Ok(cursor) = message.int_field("report_ack") else { break };
                if !(0..=report_high).contains(&cursor) { break; }
                if cursor > acknowledged {
                    outstanding.drain(..(cursor - acknowledged) as usize);
                    acknowledged = cursor;
                }
            }
            let mut send_reports = |wire: &mut std::net::TcpStream, unknown: Option<&VenueReport>, reports: &[VenueReport]| {
                let (prefix, actual) = stage_reports(sequenced, &mut report_high, &mut outstanding, unknown, reports);
                if let Some(prefix) = prefix { write_frame(wire, &prefix)?; }
                write_frame(wire, &actual)
            };
            if matches!(
                message.str_field("type"),
                Ok(protocol::VENUE_MARKET | protocol::VENUE_ORDER | protocol::INTERVAL_PAPER_ORDER)
            ) {
                let symbol = message
                    .str_field("instrument")
                    .unwrap_or(&config.instrument);
                if symbol != venue.instrument.as_str() {
                    let asset = if symbol == config.instrument {
                        AssetId::new(&config.base)?
                    } else if let Some((asset, _)) = config.spot_instruments.get(symbol) {
                        asset.clone()
                    } else {
                        write_frame(
                            &mut stream,
                            &protocol::error_message("UNKNOWN_INSTRUMENT", symbol),
                        )
                        .ok();
                        continue;
                    };
                    venue.instrument = InstrumentId::new(symbol)?;
                    venue.last_price = market_history.last_price(&venue.instrument);
                    venue.base = asset;
                }
            }
            match message.str_field("type") {
                Ok(protocol::VENUE_MARKET) => {
                    let publication = if sequenced {
                        let Ok(id) = message.int_field("publication_sequence") else { break };
                        if Some(id) != market_high.checked_add(1) { break; }
                        Some(id)
                    } else { None };
                    if let Json::Object(fields) = &mut message {
                        fields.remove("report_ack");
                        fields.remove("publication_sequence");
                    }
                    match history::MarketImage::parse(&message, &venue.instrument) {
                        Ok(image) => market_history.market(&mut venue, &tape, &message, image)?,
                        Err(err) => {
                            let _ = write_frame(&mut stream, &protocol::error_message("MARKET", &err.to_string()));
                            continue;
                        }
                    }
                    if let Some(id) = publication {
                        market_high = id;
                        if write_frame(&mut stream, &protocol::message("VENUE_MARKET_ACK").set("sequence", Json::int(id))).is_err() { break; }
                    }
                }
                Ok(kind @ (protocol::VENUE_ORDER | protocol::INTERVAL_PAPER_ORDER)) => {
                    let client = ClientOrderId::from_encoded(message.str_field("client_order_id")?)?;
                    if venue.seen_client_orders.contains_key(client.as_str()) {
                        let _ = write_frame(&mut stream, &protocol::error_message("VENUE_REJECT", "duplicate client order"));
                        continue;
                    }
                    if let Some(reference) = message.get("execution_market_ref") {
                        if reference.as_str().and_then(|value| Digest::parse_hex(value).ok())
                            .is_none_or(|value| !market_history.has_reference(&venue.instrument, value)) {
                            let _ = write_frame(&mut stream, &protocol::error_message("UNKNOWN_EXECUTION_MARKET_REF", client.as_str()));
                            continue;
                        }
                    }
                    let side = Side::parse(message.str_field("side")?)?;
                    let price = Price::parse(message.str_field("price")?)?;
                    let qty = Qty::parse(message.str_field("qty")?)?;
                    let logical = LogicalTime::new(timeline.clone(), jsonutil::now_ns());
                    // Controlled-venue canary: reject the first N orders explicitly. The
                    // venue still records the client order id as seen; no trade happens.
                    let product = myrmeon_core::ids::Product::parse(
                        message.str_field("product").unwrap_or("SPOT"),
                    )?;
                    let options = message
                        .get("perp_options")
                        .map(myrmeon_core::perp::PerpOrderOptions::from_json)
                        .transpose()?;
                    let budget=myrmeon_core::event::BuyBudget::read(&message)?;
                    let (budget,require_full) = if kind == protocol::INTERVAL_PAPER_ORDER {
                        #[cfg(not(feature="interval"))]
                        return Err(EconError::Unsupported("interval Paper feature required"));
                        #[cfg(feature="interval")]
                        crate::interval_paper::Terms::decode(&message, product, side, price, qty, budget, venue.fees.taker_bps)?
                    } else { (budget,false) };
                    let incompatible = product != config.product || budget.is_some() && (product!=myrmeon_core::ids::Product::PredictionClaim || side!=Side::Buy || !qty.is_zero())
                        || match options {
                            Some(opt) if product == myrmeon_core::ids::Product::Perpetual => {
                                let reduces = (side == Side::Sell && position.is_positive())
                                    || (side == Side::Buy && position.is_negative());
                                (opt.reduce_only
                                    && (!reduces || Cash::from(qty) > position.abs()?))
                                    || (opt.close_only && Cash::from(qty) != position.abs()?)
                                    || (reduces && Cash::from(qty) > position.abs()?)
                            }
                            None if product != myrmeon_core::ids::Product::Perpetual => false,
                            _ => true,
                        };
                    if incompatible || rejected_orders < config.reject_first_orders {
                        if !incompatible {
                            rejected_orders += 1;
                        }
                        let venue_order_id = format!("{}o{}", config.venue, venue.next_order_id);
                        venue.next_order_id += 1;
                        venue
                            .seen_client_orders
                            .insert(client.as_str().to_string(), venue_order_id.clone());
                        let report = VenueReport {
                            claim_position: None,
                            gross_quote: None,
                            venue: VenueId::new(config.venue.clone())?,
                            account: AccountId::new(config.account.clone())?,
                            instrument: venue.instrument.clone(),
                            venue_order_id,
                            client_order_id: client.as_str().to_string(),
                            native_trade_id: None,
                            kind: VenueReportKind::Rejected,
                            qty: Qty::ZERO,
                            price,
                            fee: Cash::ZERO,
                            fee_asset: AssetId::new(config.quote.clone())?,
                            time: logical,
                            provenance: if incompatible {
                                "venue:position-constraint"
                            } else {
                                "venue:controlled-reject-canary"
                            }
                            .into(),
                        };
                        market_history.finish(&tape, &report, Qty::ZERO, config.product)?;
                        if send_reports(&mut stream, None, &[report]).is_err() {
                            break;
                        }
                        continue;
                    }
                    let trades_before = venue.trades.len();
                    // Select the exact order before any matching effects. Never consume
                    // this one-shot canary on a non-target order, even if it fills first.
                    // An explicit target may be the only order in the whole session.
                    // The relative after-first-fill selector still requires a prior fill.
                    let controlled_unknown_selected = if !sequenced || controlled_unknown_fired {
                        false
                    } else if let Some(path) = &config.controlled_unknown_target_file {
                        controlled_unknown_target_matches(path, &config.account, &message)?
                    } else {
                        trades_before > 0 && config.controlled_unknown_after_first_fill
                    };
                    // The sibling has already traded. Split only the first
                    // owned ask in this disposable, armed shared PAPER lane.
                    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                    if partial && trades_before == 1
                        && config_path.with_file_name("fixture-pair").is_file()
                        && config_path.with_file_name("fixture-arm").is_file()
                    {
                        if side != Side::Buy || qty != Qty::parse("0.4")? || budget.is_some() || require_full {
                            return Err(EconError::InvalidInput("unexpected shared PAPER fixture order".into()));
                        }
                        venue.markets.get_mut(&venue.instrument)
                            .ok_or(EconError::InvalidInput("missing shared PAPER fixture depth".into()))?
                            .fixture_split_next_ask(Qty::parse("0.2")?);
                    }
                    match venue.submit_with_fill_policy(config.product, &client, side, price, qty, budget, logical, require_full) {
                        Ok(reports) => {
                            let mut cumulative = Qty::ZERO;
                            for trade in &venue.trades[trades_before..] {
                                if trade.claim_position.is_some() {
                                    return Err(EconError::InvalidInput("Polygon position in simulated trade".into()));
                                }
                                cumulative = cumulative.checked_add(trade.qty)?;
                                if config.product == myrmeon_core::ids::Product::Perpetual {
                                    position = if trade.side == Side::Buy {
                                        position.checked_add(Cash::from(trade.qty))?
                                    } else {
                                        position.checked_sub(Cash::from(trade.qty))?
                                    };
                                }
                                let record = Json::object()
                                    .set("liquidity_model", Json::str(LIQUIDITY_MODEL))
                                    .set("instrument", Json::str(venue.instrument.as_str()))
                                    .set(
                                        "client_order_id",
                                        Json::str(trade.client_order_id.clone()),
                                    )
                                    .set("venue_order_id", Json::str(trade.venue_order_id.clone()))
                                    .set("native_trade_id", Json::str(trade.native_trade_id.clone()))
                                    .set("side", Json::str(trade.side.as_str()))
                                    .set("qty", Json::str(trade.qty.to_canonical()))
                                    .set("price", Json::str(trade.price.to_canonical()))
                                    .set("fee", Json::str(trade.fee.to_canonical()))
                                    .set("fee_asset", Json::str(trade.fee_asset.as_ref().unwrap_or(&venue.quote).as_str()))
                                    .set("at_ns", Json::int(trade.at_ns));
                                let record=match trade.gross_quote {Some(n)=>record.set("gross_quote",Json::str(n.to_canonical())),None=>record};
                                tape.append(&record, true)
                                    .map_err(|e| EconError::InvalidInput(format!("tape append: {e}")))?;
                            }
                            let terminal = reports.last().filter(|report| report.kind.is_terminal())
                                .ok_or(EconError::Conflict { what: "simulated IOC has no terminal report" })?;
                            market_history.finish(&tape, terminal, cumulative, config.product)?;
                            // The venue already has the independent fill and terminal
                            // witness. UNKNOWN models the client's observation, not a
                            // fabricated fill, and is emitted only on a sequenced test lane.
                            let unknown = if controlled_unknown_selected
                                && reports.iter().any(|r| matches!(r.kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled)) {
                                // Mark before IO: stage_reports retains both frames, even
                                // if writing the UNKNOWN frame fails and the lane resumes.
                                controlled_unknown_fired = true;
                                Some(VenueReport {
                                    claim_position: None,
                                    gross_quote: None,
                                    venue: VenueId::new(config.venue.clone())?,
                                    account: AccountId::new(config.account.clone())?,
                                    instrument: venue.instrument.clone(),
                                    venue_order_id: String::new(),
                                    client_order_id: client.as_str().to_string(),
                                    native_trade_id: None,
                                    kind: VenueReportKind::Unknown,
                                    qty: Qty::ZERO,
                                    price,
                                    fee: Cash::ZERO,
                                    fee_asset: AssetId::new(config.quote.clone())?,
                                    time: terminal.time.clone(),
                                    provenance: "venue:controlled-unknown-canary".into(),
                                })
                            } else { None };
                            if send_reports(&mut stream, unknown.as_ref(), &reports).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = write_frame(
                                &mut stream,
                                &protocol::error_message("VENUE_REJECT", &err.to_string()),
                            );
                        }
                    }
                }
                Ok(VENUE_QUERY) => {
                    // Controlled order-status query stub (adapter::query_order).
                    let client = message.str_field("client_order_id")?.to_string();
                    let known = venue.seen_client_orders.get(&client).cloned();
                    let mut filled = Qty::ZERO;
                    let mut trade_count = 0i64;
                    for trade in &venue.trades {
                        if trade.client_order_id == client {
                            filled = filled.checked_add(trade.qty)?;
                            trade_count += 1;
                        }
                    }
                    let mut inventory = Json::object();
                    let primary = AssetId::new(&config.base)?;
                    let quote = AssetId::new(&config.quote)?;
                    for asset in std::iter::once(&primary).chain(std::iter::once(&quote))
                        .chain(config.spot_instruments.values().map(|(asset, _)| asset)) {
                        inventory = inventory.set(asset.as_str(), Json::str(venue.ledger.unallocated(asset).to_canonical()));
                    }
                    let reply = protocol::message(VENUE_QUERY_RESULT)
                        .set("terminal_kind", market_history.terminal_for(&client).map(|w| Json::str(w.report.kind.as_str())).unwrap_or(Json::Null))
                        .set("counterparty_inventory", inventory)
                        .set("client_order_id", Json::str(client))
                        .set("known", Json::Bool(known.is_some()))
                        .set(
                            "venue_order_id",
                            match known {
                                Some(id) => Json::str(id),
                                None => Json::Null,
                            },
                        )
                        .set("filled_qty", Json::str(filled.to_canonical()))
                        .set("trade_count", Json::int(trade_count));
                    if write_frame(&mut stream, &reply).is_err() {
                        break;
                    }
                }
                Ok(VENUE_CANCEL) => {
                    // Controlled cancel stub: IOC orders are terminal at submission in
                    // this venue, so a cancel is always refused with a typed reason.
                    let client = message.str_field("client_order_id")?.to_string();
                    let known = venue.seen_client_orders.contains_key(&client);
                    let reply = protocol::message(VENUE_CANCEL_RESULT)
                        .set("client_order_id", Json::str(client))
                        .set("accepted", Json::Bool(false))
                        .set(
                            "reason",
                            Json::str(if known {
                                "CANCEL_NOT_SUPPORTED"
                            } else {
                                "UNKNOWN_ORDER"
                            }),
                        );
                    if write_frame(&mut stream, &reply).is_err() {
                        break;
                    }
                }
                _ => {
                    let _ = write_frame(
                        &mut stream,
                        &protocol::error_message("UNEXPECTED", "unsupported venue message"),
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod fee_tests {
    use super::*;

    #[test]
    fn legacy_and_qualified_tape_fees_keep_their_execution_currency() {
        let dir = std::env::temp_dir().join(format!("myrmeon-fee-test-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("venue.json");
        let config = Json::parse(r#"{
            "product":"SPOT", "venue":"sim", "account":"acct", "instrument":"BTCUSDT",
            "base":"BTC", "quote":"USDT", "base_liquidity":"10", "quote_liquidity":"1000",
            "fee_bps":17, "spot_fees":{"basis":"BASE"}, "boot_file":"unused", "token":"test",
            "tape_path":"unused", "ready_file":"unused", "bind":"127.0.0.1:0", "timeline":"test"
        }"#).unwrap();
        jsonutil::save(&path, &config).unwrap();
        let mut cfg = VenueConfig::load(&path).unwrap();
        let tape_path = dir.join("trades");
        let mut log = DurableLog::open(&tape_path).unwrap();
        for row in [
            r#"{"client_order_id":"b","venue_order_id":"simo1","native_trade_id":"t1",
                 "side":"BUY","price":"100","qty":"1","fee":"1","at_ns":1}"#,
            r#"{"client_order_id":"s","venue_order_id":"simo2","native_trade_id":"t2",
                 "side":"SELL","price":"99","qty":"0.5","fee":"0.005","fee_asset":"BTC","at_ns":2}"#,
        ] {
            log.append(&Json::parse(row).unwrap(), true).unwrap();
        }
        for schedule in [SpotFeePolicy::Base, SpotFeePolicy::Quote] {
            cfg.spot_fees = schedule;
            let rebuilt = rebuild_from_tape(&cfg, &log).unwrap();
            assert_eq!(rebuilt.ledger.unallocated(&rebuilt.base).to_canonical(), "9.505");
            assert_eq!(rebuilt.ledger.unallocated(&rebuilt.quote).to_canonical(), "1051.5");
            assert_eq!(rebuilt.trades[0].fee_asset.as_ref(), Some(&rebuilt.quote));
            assert_eq!(rebuilt.trades[1].fee_asset.as_ref(), Some(&rebuilt.base));
        }
        let fake = log.read_all().unwrap()[0].payload.clone().set("claim_position_v1", Json::object());
        log.append(&fake, true).unwrap();
        assert!(rebuild_from_tape(&cfg, &log).is_err());
        drop(log);
        assert!(crate::recovery::read_venue_tape(&tape_path).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(tape_path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod controlled_unknown_tests {
    use super::*;

    fn report(kind: VenueReportKind) -> VenueReport {
        let fill = kind == VenueReportKind::Filled;
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("binance-spot").unwrap(),
            account: AccountId::new("fixture").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: if fill { "venue-order".into() } else { String::new() },
            client_order_id: "fixture-order".into(),
            native_trade_id: if fill { Some("venue-trade".into()) } else { None },
            kind,
            qty: if fill { Qty::parse("0.01").unwrap() } else { Qty::ZERO },
            price: Price::parse("100").unwrap(),
            fee: Cash::ZERO,
            fee_asset: AssetId::new("USDT").unwrap(),
            time: LogicalTime::new(TimelineId::new("fixture").unwrap(), 100),
            provenance: "fixture".into(),
        }
    }

    #[test]
    fn controlled_unknown_target_is_exact_not_fill_ordinal() {
        let path = std::env::temp_dir().join(format!("myrmeon-unknown-target-{}-{}.json", std::process::id(), jsonutil::now_ns()));
        let order = |client: &str, logical: &str| Json::object()
            .set("client_order_id", Json::str(client))
            .set("logical_order_id", Json::str(logical));
        let earlier = order("earlier-buy", "old-logical");
        let target = order("v2-target", "target-logical");
        assert!(!controlled_unknown_target_matches(&path, "fixture", &earlier).unwrap());
        let binding = Json::object()
            .set("schema", Json::str("myrmeon-controlled-unknown-target/1"))
            .set("account", Json::str("fixture"))
            .set("client_order_id", Json::str("v2-target"))
            .set("logical_order_id", Json::str("target-logical"));
        jsonutil::save(&path, &binding).unwrap();
        assert!(!controlled_unknown_target_matches(&path, "fixture", &earlier).unwrap());
        assert!(!controlled_unknown_target_matches(&path, "fixture", &order("v2-target", "different")).unwrap());
        assert!(!controlled_unknown_target_matches(&path, "fixture", &order("different", "target-logical")).unwrap());
        assert!(controlled_unknown_target_matches(&path, "fixture", &target).unwrap());
        assert!(controlled_unknown_target_matches(&path, "other-account", &target).is_err());
        std::fs::write(&path, b"invalid-json").unwrap();
        assert!(controlled_unknown_target_matches(&path, "fixture", &target).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn controlled_unknown_stages_both_frames_before_delivery() {
        let unknown = report(VenueReportKind::Unknown);
        let actual = report(VenueReportKind::Filled);
        let mut high = 11;
        let mut retained = std::collections::VecDeque::new();
        let (first, second) = stage_reports(true, &mut high, &mut retained, Some(&unknown), std::slice::from_ref(&actual));
        let first = first.unwrap();
        assert_eq!(high, 13);
        assert_eq!(first.int_field("report_sequence").unwrap(), 12);
        assert_eq!(second.int_field("report_sequence").unwrap(), 13);
        assert_eq!(retained.len(), 2);
        assert_eq!(retained[0], first);
        assert_eq!(retained[1], second);
        // If sending the first frame fails, both already exist; if only the
        // first is ACKed, the exact original actual frame remains for resume.
        retained.pop_front();
        assert_eq!(retained.front(), Some(&second));
        assert_eq!(second.get("reports").unwrap().as_array().unwrap()[0], actual.to_json());
    }

    #[test]
    fn controlled_unknown_default_path_stages_only_actual_report() {
        let actual = report(VenueReportKind::Filled);
        let mut high = 7;
        let mut retained = std::collections::VecDeque::new();
        let (first, second) = stage_reports(true, &mut high, &mut retained, None, std::slice::from_ref(&actual));
        assert!(first.is_none());
        assert_eq!(high, 8);
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0], second);
        let (first, legacy) = stage_reports(false, &mut high, &mut retained, None, std::slice::from_ref(&actual));
        assert!(first.is_none());
        assert!(legacy.get("report_sequence").is_none());
        assert_eq!(high, 8);
        assert_eq!(retained.len(), 1);
    }
}
