use super::{
    input_io, synthesize_event, ArchiveProjection, ChannelKind, Continuity, DecodeStats, EconError,
    HistoricalFeedConfig, HistoricalFeedOptions, HistoricalFormat, MarketPayload,
    NormalizedMarketEvent, Price, Product, Qty, ReplayInput, Result, TimelineId,
};
use myrmeon_core::ids::Side;
use myrmeon_core::wire_capabilities::{BINANCE_SPOT_SCHEMA, BINANCE_USDM_SCHEMA};
use std::io::{BufRead, BufReader, Read};

const MAX_CSV_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_SELECTED_EVENTS: usize = 2_000_000;
const MAX_LINE_BYTES: u64 = 1024;

fn invalid(reason: impl std::fmt::Display) -> EconError {
    EconError::InvalidInput(format!("Binance trade archive: {reason}"))
}

pub(super) fn decode(
    feed: &HistoricalFeedConfig,
    input: &ReplayInput,
    timeline: &TimelineId,
    options: &HistoricalFeedOptions,
    mut stats: DecodeStats,
    mut emit: impl FnMut(NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    let spot = match (
        feed.binding.product,
        feed.binding.venue.as_str(),
        feed.binding.schema_version.as_str(),
    ) {
        (Product::Spot, "binance-spot", BINANCE_SPOT_SCHEMA) => true,
        (Product::Perpetual, "binance-usdm" | "binance-perp", BINANCE_USDM_SCHEMA) => false,
        _ => return Err(invalid("binding must use the Spot or USD-M Binance schema")),
    };
    let aggregate = feed.format == HistoricalFormat::BinanceAggregateTradeZip;
    let (stream, channel, occurrence_prefix) = if aggregate {
        ("aggTrades", ChannelKind::Trade, "trade")
    } else {
        ("trades", ChannelKind::IndividualTrade, "individual-trade")
    };
    if feed.binding.channel != channel || feed.binding.required_depth != 0 {
        return Err(invalid(
            "binding channel/depth does not match archive stream",
        ));
    }
    let delay = options
        .archive_visibility_delay_ns
        .filter(|delay| *delay >= 0)
        .ok_or_else(|| {
            invalid(
                "declare archive_visibility_delay_ns because exchange files lack a receipt clock",
            )
        })?;
    let mut zip = zip::ZipArchive::new(input.file()?).map_err(invalid)?;
    if zip.len() != 1 {
        return Err(invalid("expected exactly one CSV entry"));
    }
    let entry = zip.by_index(0).map_err(invalid)?;
    let prefix = format!("{}-{stream}-", feed.binding.instrument.as_str());
    let name = entry.name().map_err(invalid)?;
    let date = name
        .strip_prefix(&prefix)
        .and_then(|name| name.strip_suffix(".csv"))
        .filter(|date| {
            matches!(date.len(), 7 | 10)
                && date.bytes().enumerate().all(|(i, b)| {
                    if i == 4 || i == 7 {
                        b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                })
        });
    let date = date
        .filter(|_| entry.is_file() && entry.size() <= MAX_CSV_BYTES)
        .ok_or_else(|| {
            invalid("CSV entry does not match the declared instrument, format, or size limit")
        })?;
    let archive_identity = format!(
        "{}; Binance {stream}; {date}; modeled receipt/visibility delay {delay} ns",
        feed.provenance
    );
    let aggregate_columns = 7;
    let individual_columns = 6;
    let expected = (if aggregate {
        aggregate_columns
    } else {
        individual_columns
    }) + usize::from(spot);
    let clock_index = if aggregate { 5 } else { 4 };
    let mut csv = BufReader::new(entry);
    let mut row = String::new();
    let mut selected = 0;
    let mut previous: Option<(i64, i64)> = None;
    loop {
        row.clear();
        if csv
            .by_ref()
            .take(MAX_LINE_BYTES + 1)
            .read_line(&mut row)
            .map_err(input_io)?
            == 0
        {
            break;
        }
        if row.len() as u64 > MAX_LINE_BYTES {
            return Err(invalid("CSV row exceeds the length limit"));
        }
        let row = row.trim_end_matches(['\r', '\n']);
        let mut fields = [""; 8];
        let mut count = 0;
        for field in row.split(',') {
            *fields
                .get_mut(count)
                .ok_or_else(|| invalid("too many CSV columns"))? = field;
            count += 1;
        }
        if !spot
            && stats.input_rows_total == 0
            && previous.is_none()
            && matches!(fields[0], "id" | "agg_trade_id")
        {
            validate_header(&fields[..count], aggregate)?;
            previous = Some((-1, -1));
            continue;
        }
        if count != expected {
            return Err(invalid(
                "CSV column count does not match Spot/USD-M or trade granularity",
            ));
        }
        stats.input_rows_total += 1;
        let id = nonnegative(fields[0], "trade ID")?;
        let clock = nonnegative(fields[clock_index], "exchange trade timestamp")?;
        // Spot files from January 2025 use microseconds. Original USD-M and
        // earlier Spot files use milliseconds.
        let scale = if spot && clock >= 1_000_000_000_000_000 {
            1_000
        } else {
            1_000_000
        };
        let occurred = clock
            .checked_mul(scale)
            .ok_or_else(|| invalid("exchange timestamp overflow"))?;
        let available = occurred
            .checked_add(delay)
            .ok_or_else(|| invalid("modeled timestamp overflow"))?;
        if previous.is_some_and(|(prior_id, prior_time)| prior_id >= id || prior_time > occurred) {
            return Err(invalid(
                "native ID or exchange time is out of publication order",
            ));
        }
        previous = Some((id, occurred));
        let bounds = stats.archive_bounds.get_or_insert((available, available));
        bounds.1 = available;
        let side = match fields[clock_index + 1] {
            "true" | "True" => Some(Side::Sell),
            "false" | "False" => Some(Side::Buy),
            "" => None,
            _ => return Err(invalid("invalid isBuyerMaker value")),
        };
        let price = Price::parse(fields[1])?;
        let qty = Qty::parse(fields[2])?;
        if !price.is_positive() || !qty.is_positive() {
            return Err(invalid("trade price and quantity must be positive"));
        }
        let payload = if aggregate {
            let first = nonnegative(fields[3], "first trade ID")?;
            let last = nonnegative(fields[4], "last trade ID")?;
            if last < first {
                return Err(invalid("aggregate trade ID range is reversed"));
            }
            MarketPayload::AggregateTrade {
                price,
                qty,
                side,
                first_trade_id: Some(first),
                last_trade_id: Some(last),
            }
        } else {
            if !myrmeon_core::fixed::Cash::parse(fields[3])?.is_positive() {
                return Err(invalid("trade quote quantity must be positive"));
            }
            MarketPayload::IndividualTrade { price, qty, side }
        };
        if options
            .archive_visibility_window
            .is_some_and(|(start, end)| !(start..=end).contains(&available))
        {
            continue;
        }
        if selected == MAX_SELECTED_EVENTS {
            return Err(invalid(
                "selected archive window exceeds two million trades; select a narrower range",
            ));
        }
        selected += 1;
        emit(synthesize_event(
            &feed.binding,
            payload,
            occurred,
            available,
            available,
            stats.input_rows_total,
            1,
            format!("{occurrence_prefix}:{id}"),
            timeline,
            &archive_identity,
            &feed.rules_version,
            Continuity::complete(),
        )?, None)?;
    }
    Ok(stats)
}

fn nonnegative(field: &str, name: &str) -> Result<i64> {
    field
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or_else(|| invalid(format!("invalid {name}")))
}

fn validate_header(fields: &[&str], aggregate: bool) -> Result<()> {
    let matches = if aggregate {
        matches!(
            fields,
            [
                "agg_trade_id",
                "price",
                "quantity",
                "first_trade_id",
                "last_trade_id",
                "transact_time",
                "is_buyer_maker"
            ]
        )
    } else {
        matches!(
            fields,
            ["id", "price", "qty", "quote_qty", "time", "is_buyer_maker"]
        )
    };
    if !matches {
        return Err(invalid("unrecognized USD-M CSV header"));
    }
    Ok(())
}
