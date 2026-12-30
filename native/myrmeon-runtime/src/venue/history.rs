use super::VenueConfig;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{Level, VenueReport, VenueReportKind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Digest, InstrumentId, Product, Side};
use myrmeon_core::json::Json;
use myrmeon_core::simulation::{validate_book, SimVenueState, LIQUIDITY_MODEL};
use myrmeon_platform::durable::{DurableLog, Record};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;

#[derive(Debug, Clone)]
pub struct VenueTerminalWitness {
    pub report: VenueReport,
    pub cumulative_qty: Qty,
    pub product: Product,
}

// Both observations must actually be absent. An inaccessible path or a
// dangling link is not evidence that the operator never supplied a history.
pub(crate) fn venue_history_absent(tape: &Path) -> bool {
    [tape, history_path(tape).as_path()].into_iter().all(|path|
        matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
}

fn history_path(tape: &Path) -> PathBuf {
    let mut path = tape.as_os_str().to_owned();
    path.push(".market-journal");
    PathBuf::from(path)
}

fn invalid(detail: impl std::fmt::Display) -> EconError {
    EconError::InvalidInput(format!("simulated market journal: {detail}"))
}

fn read_records(path: &Path) -> Result<Vec<Record>> {
    DurableLog::read_verified(path).map_err(invalid)
}

fn anchor(row: &Json, trades: &[Record], previous: usize) -> Result<usize> {
    let prefix = usize::try_from(row.int_field("trade_prefix")?).map_err(invalid)?;
    if prefix < previous || prefix > trades.len() {
        return Err(invalid("trade prefix outside tape"));
    }
    let digest = if prefix == 0 {
        Digest::ZERO
    } else {
        trades[prefix - 1].digest
    };
    if row.str_field("trade_digest")? != digest.hex() {
        return Err(invalid("trade prefix digest mismatch"));
    }
    Ok(prefix)
}

fn append(log: &mut DurableLog, tape: &DurableLog, row: Json) -> Result<()> {
    let row = row
        .set("trade_prefix", Json::int(tape.last_sequence() as i64))
        .set("trade_digest", Json::str(tape.last_digest().hex()));
    log.append(&row, true).map_err(invalid)?;
    Ok(())
}

pub(super) struct MarketImage {
    generation: u64,
    sequence: u64,
    instrument: InstrumentId,
    bids: Vec<Level>,
    asks: Vec<Level>,
    last_price: Option<Price>,
    reference: Option<Digest>,
    new_baseline: bool,
}

impl MarketImage {
    pub(super) fn parse(message: &Json, instrument: &InstrumentId) -> Result<Self> {
        let side = |field| {
            message
                .get(field)
                .and_then(Json::as_array)
                .ok_or_else(|| invalid("missing market side"))?
                .iter()
                .map(Level::from_json)
                .collect::<Result<Vec<_>>>()
        };
        let bids = side("bids")?;
        let asks = side("asks")?;
        validate_book(&bids, &asks)?;
        Ok(Self {
            generation: u64::try_from(
                message
                    .get("source_generation")
                    .map(|_| message.int_field("source_generation"))
                    .transpose()?
                    .unwrap_or(0),
            )
            .map_err(invalid)?,
            sequence: u64::try_from(message.int_field("seq")?).map_err(invalid)?,
            instrument: instrument.clone(),
            bids,
            asks,
            last_price: message
                .get("last_price")
                .and_then(Json::as_str)
                .map(Price::parse)
                .transpose()?,
            reference: message
                .get("execution_market_ref")
                .map(|_| {
                    message
                        .str_field("execution_market_ref")
                        .and_then(Digest::parse_hex)
                })
                .transpose()?,
            new_baseline: message
                .get("new_liquidity_baseline")
                .map(|_| message.bool_field("new_liquidity_baseline"))
                .transpose()?
                .unwrap_or(false),
        })
    }
}

#[derive(Default)]
struct MarketIndex {
    cursors: BTreeMap<InstrumentId, (u64, u64)>,
    references: BTreeMap<Digest, InstrumentId>,
    terminals: BTreeMap<String, VenueTerminalWitness>,
    terminal_order: Vec<String>,
    last_prices: BTreeMap<InstrumentId, Price>,
    legacy_trade_prefix: usize,
}

impl MarketIndex {
    fn apply_market(&mut self, venue: &mut SimVenueState, image: MarketImage) -> Result<()> {
        let cursor = (image.generation, image.sequence);
        let prior = self.cursors.insert(image.instrument.clone(), cursor);
        if prior.is_some_and(|prior| cursor <= prior) {
            return Err(invalid("recorded market cursor regression"));
        }
        let pool = venue.markets.entry(image.instrument.clone()).or_default();
        if image.new_baseline || prior.is_some_and(|prior| prior.0 != image.generation) {
            *pool = Default::default();
        }
        pool.observe(&image.bids, &image.asks)?;
        if let Some(price) = image.last_price {
            self.last_prices.insert(image.instrument.clone(), price);
            if image.instrument == venue.instrument {
                venue.last_price = Some(price);
            }
        }
        if let Some(reference) = image.reference {
            self.references.insert(reference, image.instrument);
        }
        Ok(())
    }
}

struct OrderFills<'a> {
    instrument: &'a str,
    venue_order: &'a str,
    side: Side,
    total: Qty,
    last: &'a Json,
}

fn terminal(
    row: &Json,
    cumulative: &BTreeMap<&str, OrderFills<'_>>,
) -> Result<VenueTerminalWitness> {
    let report = VenueReport::from_json(
        row.get("report")
            .ok_or_else(|| invalid("missing terminal report"))?,
    )?;
    let total = Qty::parse(row.str_field("cumulative_qty")?)?;
    let fills = cumulative.get(report.client_order_id.as_str());
    if !report.kind.is_terminal()
        || report.claim_position.is_some()
        || report.client_order_id.trim().is_empty()
        || report.venue_order_id.trim().is_empty()
        || fills.is_some_and(|f| {
            f.instrument != report.instrument.as_str()
                || f.venue_order != report.venue_order_id.as_str()
        })
        || fills.map_or(Qty::ZERO, |f| f.total) != total
        || (report.kind == VenueReportKind::Filled && (!total.is_positive() || report.qty > total))
        || (matches!(
            report.kind,
            VenueReportKind::Canceled | VenueReportKind::Expired
        ) && report.qty != total)
        || (report.kind == VenueReportKind::Rejected && !total.is_zero())
    {
        return Err(invalid(
            "terminal report conflicts with independent trade tape",
        ));
    }
    if report.kind == VenueReportKind::Filled {
        let trade = fills.expect("positive tape cumulative").last;
        let gross = trade
            .get("gross_quote")
            .map(|_| Cash::parse(trade.str_field("gross_quote")?))
            .transpose()?;
        if report.native_trade_id.as_deref() != Some(trade.str_field("native_trade_id")?)
            || report.qty != Qty::parse(trade.str_field("qty")?)?
            || report.price != Price::parse(trade.str_field("price")?)?
            || report.gross_quote != gross
            || report.fee != Cash::parse(trade.str_field("fee")?)?
            || report.fee_asset.as_str() != trade.str_field("fee_asset")?
            || report.time.ticks_ns != trade.int_field("at_ns")?
        {
            return Err(invalid(
                "final fill report differs from independent tape row",
            ));
        }
    }
    Ok(VenueTerminalWitness {
        report,
        cumulative_qty: total,
        product: Product::parse(row.str_field("product")?)?,
    })
}

/// Walk both verified chains in their observed order. A process death after a trade
/// append and before its terminal append still consumes the trade at the correct price.
fn restore(
    entries: &[Record],
    trades: &[Record],
    mut venue: Option<&mut SimVenueState>,
) -> Result<MarketIndex> {
    let mut index = MarketIndex::default();
    let header = entries
        .first()
        .ok_or_else(|| invalid("missing model header"))?;
    let header = &header.payload;
    if header.str_field("kind")? != "BASELINE" || header.str_field("model")? != LIQUIDITY_MODEL {
        return Err(invalid("unrecognized model header"));
    }
    let default_symbol = header.str_field("instrument")?;
    let mut previous = anchor(header, trades, 0)?;
    index.legacy_trade_prefix = previous;
    // SimVenue allocates order and trade IDs across the account. Reserve legacy
    // identities without treating pre-baseline fills as new market consumption.
    let mut legacy_clients = BTreeSet::new();
    let mut venue_orders = BTreeSet::new();
    let mut trade_ids = BTreeSet::new();
    for record in &trades[..previous] {
        let trade = &record.payload;
        if trade.get("liquidity_model").is_some() {
            return Err(invalid("versioned trade predates its market evidence"));
        }
        legacy_clients.insert(trade.str_field("client_order_id")?);
        venue_orders.insert(trade.str_field("venue_order_id")?.to_owned());
        trade_ids.insert(trade.str_field("native_trade_id")?);
    }
    let mut cumulative = BTreeMap::new();
    for entry in entries
        .iter()
        .skip(1)
        .map(Some)
        .chain(std::iter::once(None))
    {
        let prefix = match entry {
            Some(record) => anchor(&record.payload, trades, previous)?,
            None => trades.len(),
        };
        for record in &trades[previous..prefix] {
            let trade = &record.payload;
            if trade.str_field("liquidity_model")? != LIQUIDITY_MODEL {
                return Err(invalid("trade model mismatch"));
            }
            let client = trade.str_field("client_order_id")?;
            let order = trade.str_field("venue_order_id")?;
            let native = trade.str_field("native_trade_id")?;
            let symbol = trade.config_str("instrument")?.unwrap_or(default_symbol);
            let side = Side::parse(trade.str_field("side")?)?;
            let qty = Qty::parse(trade.str_field("qty")?)?;
            if client.trim().is_empty() || order.trim().is_empty() || !qty.is_positive() {
                return Err(invalid("invalid simulated trade identity or quantity"));
            }
            // Check every interval, including the unanchored suffix after the
            // last journal row. A crash can leave a new order without a terminal.
            if index.terminals.contains_key(client) || legacy_clients.contains(client) {
                return Err(invalid("trade after closed simulated order"));
            }
            if native.trim().is_empty() || !trade_ids.insert(native) {
                return Err(invalid("missing or repeated simulated trade ID"));
            }
            if !cumulative.contains_key(client) && !venue_orders.insert(order.to_owned()) {
                return Err(invalid("simulated venue order belongs to another client"));
            }
            let fills = cumulative.entry(client).or_insert(OrderFills {
                instrument: symbol,
                venue_order: order,
                side,
                total: Qty::ZERO,
                last: trade,
            });
            if fills.instrument != symbol || fills.venue_order != order || fills.side != side {
                return Err(invalid("simulated order changed across fills"));
            }
            fills.total = fills.total.checked_add(qty)?;
            fills.last = trade;
            if let Some(state) = venue.as_deref_mut() {
                state
                    .markets
                    .get_mut(&InstrumentId::new(symbol)?)
                    .ok_or_else(|| invalid("trade has no published market"))?
                    .consume_fill(side, Price::parse(trade.str_field("price")?)?, qty)?;
            }
        }
        previous = prefix;
        let Some(row) = entry.map(|record| &record.payload) else {
            break;
        };
        match row.str_field("kind")? {
            "MARKET" => {
                if let Some(state) = venue.as_deref_mut() {
                    let symbol = InstrumentId::new(row.str_field("instrument")?)?;
                    let image = MarketImage::parse(row, &symbol)?;
                    index.apply_market(state, image)?;
                }
            }
            "TERMINAL" => {
                let witness = terminal(row, &cumulative)?;
                let report = &witness.report;
                let client = report.client_order_id.as_str();
                if legacy_clients.contains(client)
                    || (cumulative.remove(client).is_none()
                        && !venue_orders.insert(report.venue_order_id.clone()))
                {
                    return Err(invalid("terminal reuses a simulated order identity"));
                }
                if report.venue.as_str() != header.str_field("venue")?
                    || report.account.as_str() != header.str_field("account")?
                    || witness.product.as_str() != header.str_field("product")?
                {
                    return Err(invalid("terminal scope mismatch"));
                }
                if let Some(state) = venue.as_deref_mut() {
                    state.seen_client_orders.insert(
                        report.client_order_id.clone(),
                        report.venue_order_id.clone(),
                    );
                    observe_order_id(state, &report.venue_order_id)?;
                }
                index.terminal_order.push(report.client_order_id.clone());
                if index
                    .terminals
                    .insert(report.client_order_id.clone(), witness)
                    .is_some()
                {
                    return Err(invalid("duplicate terminal order identity"));
                }
            }
            _ => return Err(invalid("unknown market journal row")),
        }
    }
    Ok(index)
}

pub(super) fn observe_order_id(venue: &mut SimVenueState, id: &str) -> Result<()> {
    if let Some(suffix) = id.strip_prefix(&format!("{}o", venue.venue.as_str())) {
        let ordinal = suffix.parse::<u64>().map_err(invalid)?;
        venue.next_order_id = venue.next_order_id.max(
            ordinal
                .checked_add(1)
                .ok_or_else(|| invalid("order ID overflow"))?,
        );
    }
    Ok(())
}

/// The companion may be absent for legacy trade-only tapes. An empty witness set
/// supplies no terminal evidence. Digest/cross-tape failures are errors.
pub fn read_terminal_witness(tape_path: &Path) -> Result<Vec<VenueTerminalWitness>> {
    read_venue_history(tape_path).map(|(_, terminals, _)| terminals)
}

/// Return the exact records checked against the companion. Recovery must
/// never post a different read or a tape whose companion was rejected.
pub(crate) fn read_venue_history(
    tape_path: &Path,
) -> Result<(Vec<Record>, Vec<VenueTerminalWitness>, Option<Json>)> {
    let path = history_path(tape_path);
    if !path.try_exists().map_err(invalid)? {
        let trades = read_records(tape_path)?;
        if trades
            .iter()
            .any(|trade| trade.payload.get("liquidity_model").is_some())
        {
            return Err(invalid("missing terminal journal for versioned trade tape"));
        }
        return Ok((trades, Vec::new(), None));
    }
    // Read the companion first so every trade prefix it references has already been written.
    let entries = read_records(&path)?;
    let trades = read_records(tape_path)?;
    let mut index = restore(&entries, &trades, None)?;
    let terminals = index
        .terminal_order
        .into_iter()
        .map(|client| index.terminals.remove(&client).expect("durable terminal"))
        .collect();
    Ok((trades, terminals, Some(entries[0].payload.clone())))
}

pub(super) struct MarketHistory {
    journal: DurableLog,
    index: MarketIndex,
}

impl MarketHistory {
    pub(super) fn open(
        config: &VenueConfig,
        tape: &DurableLog,
        venue: &mut SimVenueState,
    ) -> Result<Self> {
        let mut journal = DurableLog::open_single_writer(&history_path(tape.path())).map_err(invalid)?;
        let trades = tape.read_all().map_err(invalid)?;
        if journal.records() == 0 {
            if trades
                .iter()
                .any(|r| r.payload.get("liquidity_model").is_some())
            {
                return Err(invalid("missing market history for versioned trades"));
            }
            append(
                &mut journal,
                tape,
                Json::object()
                    .set("kind", Json::str("BASELINE"))
                    .set("model", Json::str(LIQUIDITY_MODEL))
                    .set("venue", Json::str(&config.venue))
                    .set("account", Json::str(&config.account))
                    .set("product", Json::str(config.product.as_str()))
                    .set("instrument", Json::str(&config.instrument)),
            )?;
        }
        let entries = journal.read_all().map_err(invalid)?;
        let header = &entries[0].payload;
        if header.str_field("venue")? != config.venue
            || header.str_field("account")? != config.account
            || header.str_field("product")? != config.product.as_str()
            || header.str_field("instrument")? != config.instrument
        {
            return Err(invalid(
                "market history belongs to another configured domain",
            ));
        }
        Ok(Self {
            index: restore(&entries, &trades, Some(venue))?,
            journal,
        })
    }

    pub(super) fn market(
        &mut self,
        venue: &mut SimVenueState,
        tape: &DurableLog,
        message: &Json,
        image: MarketImage,
    ) -> Result<()> {
        if self
            .index
            .cursors
            .get(&image.instrument)
            .is_some_and(|prior| (image.generation, image.sequence) <= *prior)
        {
            return Ok(());
        }
        if image
            .reference
            .is_some_and(|reference| self.index.references.contains_key(&reference))
        {
            return Ok(());
        }
        let row = message
            .clone()
            .set("kind", Json::str("MARKET"))
            .set("instrument", Json::str(image.instrument.as_str()));
        append(&mut self.journal, tape, row)?;
        self.index.apply_market(venue, image)
    }

    pub(super) fn has_reference(&self, instrument: &InstrumentId, reference: Digest) -> bool {
        self.index.references.get(&reference) == Some(instrument)
    }

    pub(super) fn finish(
        &mut self,
        tape: &DurableLog,
        report: &VenueReport,
        cumulative_qty: Qty,
        product: Product,
    ) -> Result<()> {
        if report.claim_position.is_some() {
            return Err(invalid("Polygon position in simulated terminal"));
        }
        append(
            &mut self.journal,
            tape,
            Json::object()
                .set("kind", Json::str("TERMINAL"))
                .set("report", report.to_json())
                .set("cumulative_qty", Json::str(cumulative_qty.to_canonical()))
                .set("product", Json::str(product.as_str())),
        )?;
        self.index.terminals.insert(
            report.client_order_id.clone(),
            VenueTerminalWitness {
                report: report.clone(),
                cumulative_qty,
                product,
            },
        );
        Ok(())
    }

    pub(super) fn terminal_for(&self, client: &str) -> Option<&VenueTerminalWitness> {
        self.index.terminals.get(client)
    }
    pub(super) fn last_price(&self, instrument: &InstrumentId) -> Option<Price> {
        self.index.last_prices.get(instrument).copied()
    }
    pub(super) fn legacy_trade_prefix(&self) -> usize {
        self.index.legacy_trade_prefix
    }
}
