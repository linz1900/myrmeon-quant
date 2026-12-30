//! Offline columnar storage for validated Reader facts. Both research and replay use this reader.

use crate::historical_adapter::{
    visit_native_text, ArchiveProjection, DecodeStats, HistoricalFeedConfig, HistoricalFormat, NativeRows,
};
use myrmeon_core::{
    error::{EconError, Result},
    json::Json,
    market::NormalizedMarketEvent,
};
use parquet::{
    basic::Compression,
    data_type::{ByteArray, ByteArrayType, Int64Type},
    file::{
        metadata::KeyValue,
        properties::WriterProperties,
        reader::{FileReader, SerializedFileReader},
        writer::SerializedFileWriter,
    },
    record::RowAccessor,
    schema::parser::parse_message_type,
};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
};

const FORMAT: &str = "myrmeon-normalized-market-parquet/3";
const MAX_GROUP_ROWS: usize = 4096;
const GROUP_TARGET_BYTES: usize = 8 << 20;
const SCHEMA: &str = "message myrmeon_market {
    REQUIRED INT64 available_at_ns;
    OPTIONAL INT64 occurred_at_ns;
    REQUIRED INT64 received_at_ns;
    REQUIRED INT64 source_generation;
    REQUIRED INT64 source_sequence;
    REQUIRED BYTE_ARRAY venue (UTF8);
    REQUIRED BYTE_ARRAY product (UTF8);
    REQUIRED BYTE_ARRAY instrument (UTF8);
    REQUIRED BYTE_ARRAY channel (UTF8);
    REQUIRED BYTE_ARRAY native_occurrence (UTF8);
    REQUIRED BYTE_ARRAY event_json (UTF8);
    OPTIONAL INT64 projection_previous_sequence;
    OPTIONAL INT64 projection_last_omitted_book_sequence;
}";
const PROJECTION_COLUMNS: &str = "    OPTIONAL INT64 projection_previous_sequence;
    OPTIONAL INT64 projection_last_omitted_book_sequence;
";

struct RowToWrite {
    event: NormalizedMarketEvent,
    json: String,
    projection: Option<ArchiveProjection>,
}

fn invalid(error: impl std::fmt::Display) -> EconError {
    EconError::InvalidInput(format!("normalized Parquet: {error}"))
}

fn clocks(event: &NormalizedMarketEvent) -> [Option<i64>; 5] {
    [
        Some(event.available_at_ns),
        event.occurred_at_ns,
        Some(event.received_at_ns),
        Some(event.source_generation as i64),
        Some(event.source_sequence as i64),
    ]
}

fn identity(event: &NormalizedMarketEvent) -> [&str; 5] {
    [
        event.binding.venue.as_str(),
        event.binding.product.as_str(),
        event.binding.instrument.as_str(),
        event.kind.as_str(),
        &event.native_occurrence_id,
    ]
}

fn write_group(
    writer: &mut SerializedFileWriter<File>,
    rows: &[RowToWrite],
) -> Result<()> {
    let mut group = writer.next_row_group().map_err(invalid)?;
    for index in 0..5 {
        let mut column = group
            .next_column()
            .map_err(invalid)?
            .ok_or_else(|| invalid("missing clock column"))?;
        let values = rows
            .iter()
            .map(|row| clocks(&row.event)[index])
            .collect::<Vec<_>>();
        let levels = (index == 1).then(|| values.iter().map(|v| i16::from(v.is_some())).collect::<Vec<_>>());
        let present: Vec<i64> = values.into_iter().flatten().collect();
        column
            .typed::<Int64Type>()
            .write_batch(&present, levels.as_deref(), None)
            .map_err(invalid)?;
        column.close().map_err(invalid)?;
    }
    for index in 0..6 {
        let mut column = group
            .next_column()
            .map_err(invalid)?
            .ok_or_else(|| invalid("missing text column"))?;
        let values = rows
            .iter()
            .map(|row| {
                let value = if index == 5 {
                    row.json.as_str()
                } else {
                    identity(&row.event)[index]
                };
                ByteArray::from(value.as_bytes().to_vec())
            })
            .collect::<Vec<_>>();
        column
            .typed::<ByteArrayType>()
            .write_batch(&values, None, None)
            .map_err(invalid)?;
        column.close().map_err(invalid)?;
    }
    for last_book in [false, true] {
        let mut column = group.next_column().map_err(invalid)?
            .ok_or_else(|| invalid("missing projection column"))?;
        let values = rows.iter().map(|row| row.projection.and_then(|projection| {
            if last_book { projection.last_omitted_book_sequence }
            else { Some(projection.previous_sequence) }
        })).collect::<Vec<_>>();
        let levels = values.iter().map(|value| i16::from(value.is_some())).collect::<Vec<_>>();
        let present = values.into_iter().flatten().map(|value| value as i64).collect::<Vec<_>>();
        column.typed::<Int64Type>().write_batch(&present, Some(&levels), None).map_err(invalid)?;
        column.close().map_err(invalid)?;
    }
    group.close().map_err(invalid)?;
    Ok(())
}

struct StagingFile(PathBuf);

impl Drop for StagingFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn normalize(
    feed: &HistoricalFeedConfig,
    reader_archive: bool,
    output: &Path,
) -> Result<Json> {
    if feed.format != HistoricalFormat::NormalizedMarketEventJsonl {
        return Err(invalid("expected a native JSONL source description"));
    }
    feed.binding.validate()?;
    let nonce = getrandom::u64().map_err(invalid)?;
    let temporary = output.with_extension(format!("stage-{nonce:016x}"));
    let staged = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(invalid)?;
    let staging = StagingFile(temporary);
    let properties = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let schema = Arc::new(parse_message_type(SCHEMA).map_err(invalid)?);
    let mut writer =
        SerializedFileWriter::new(staged, schema, Arc::new(properties)).map_err(invalid)?;
    let mut rows = Vec::with_capacity(MAX_GROUP_ROWS);
    let mut group_bytes = 0usize;
    let stats = visit_native_text(feed, reader_archive, |row, event, projection| {
        let json = row.canonical_string();
        group_bytes = group_bytes.saturating_add(json.len());
        rows.push(RowToWrite { event, json, projection });
        if rows.len() == MAX_GROUP_ROWS || group_bytes >= GROUP_TARGET_BYTES {
            group_bytes = 0;
            write_group(&mut writer, &rows)?;
            rows.clear();
        }
        Ok(())
    })?;
    let unique = stats.input_rows_total - stats.duplicates_dropped;
    if unique == 0 {
        return Err(invalid("sealed source has no matching native events"));
    }
    if !rows.is_empty() {
        write_group(&mut writer, &rows)?;
    }
    for (key, value) in [
        ("myrmeon.schema", FORMAT.into()),
        (
            "myrmeon.duplicates_dropped",
            stats.duplicates_dropped.to_string(),
        ),
        (
            "myrmeon.skipped_blank_lines",
            stats.skipped_blank_lines.to_string(),
        ),
        (
            "myrmeon.depth_takeovers",
            Json::array(stats.takeovers.iter().map(|takeover| takeover.to_json()).collect())
                .canonical_string(),
        ),
    ] {
        writer.append_key_value_metadata(KeyValue::new(key.into(), Some(value)));
    }
    writer
        .into_inner()
        .map_err(invalid)?
        .sync_all()
        .map_err(invalid)?;
    // The completed file becomes visible atomically. No existing sealed artifact is replaced.
    fs::hard_link(&staging.0, output).map_err(invalid)?;
    Ok(Json::object()
        .set("schema", Json::str(FORMAT))
        .set(
            "format",
            Json::str(HistoricalFormat::NormalizedMarketEventParquet.as_str()),
        )
        .set("input_rows", Json::int(stats.input_rows_total as i64))
        .set("rows", Json::int(unique as i64))
        .set(
            "duplicates_dropped",
            Json::int(stats.duplicates_dropped as i64),
        ))
}

pub(crate) fn visit(
    feed: &HistoricalFeedConfig,
    visit: impl FnMut(Json, NormalizedMarketEvent) -> Result<()>,
) -> Result<DecodeStats> {
    visit_file(feed, File::open(&feed.path).map_err(invalid)?, None, visit)
}

/// The sealed writer validates availability order. Exact column statistics are
/// required for every group before the decoder can omit any part of the file.
/// Keep one group on each relevant edge for cadence and sequence evidence.
#[derive(Clone, Copy)]
pub(crate) struct ReplayRowWindow {
    pub start: i64,
    pub end: i64,
    pub isolated_non_book_source: bool,
}

struct RowGroupSelection {
    groups: std::ops::Range<usize>,
    bytes: i64,
    archive_bounds: (i64, i64),
}

fn select_row_groups(
    metadata: &parquet::file::metadata::ParquetMetaData,
    window: ReplayRowWindow,
) -> Option<RowGroupSelection> {
    use parquet::file::statistics::Statistics;
    let row_groups = metadata.row_groups();
    if row_groups.len() < 2 {
        return None;
    }
    let mut previous_max = None;
    let mut archive_first = None;
    let mut first_at_or_after_start = row_groups.len();
    let mut first_after_end = row_groups.len();
    let mut spans_end = false;
    for (index, group) in row_groups.iter().enumerate() {
        let statistics = group.columns().first()?.statistics()?;
        if !statistics.min_is_exact() || !statistics.max_is_exact() {
            return None;
        }
        let (min, max) = match statistics {
            Statistics::Int64(typed) => (*typed.min_opt()?, *typed.max_opt()?),
            _ => return None,
        };
        if min > max || previous_max.is_some_and(|previous| previous > min) {
            return None;
        }
        archive_first.get_or_insert(min);
        previous_max = Some(max);
        if max >= window.start {
            first_at_or_after_start = first_at_or_after_start.min(index);
        }
        if min > window.end {
            first_after_end = first_after_end.min(index);
        } else if max > window.end {
            spans_end = true;
        }
    }
    let mut start = if window.isolated_non_book_source { first_at_or_after_start.saturating_sub(1) } else { 0 };
    // A leading group can contain a higher generation than the selected
    // rows. Only skip it if the retained boundary proves it cannot move
    // the producer cursor backwards. Column 3 is source_generation.
    if start > 0 {
        let generation_range = |index: usize| {
            let stats = row_groups[index].columns().get(3)?.statistics()?;
            if !stats.min_is_exact() || !stats.max_is_exact() { return None; }
            let Statistics::Int64(values) = stats else { return None; };
            let (min, max) = (*values.min_opt()?, *values.max_opt()?);
            (min >= 0 && min <= max).then_some((min, max))
        };
        let proven = generation_range(start).is_some_and(|(first_min, _)| {
            (0..start).all(|index| generation_range(index).is_some_and(|(_, max)| max <= first_min))
        });
        if !proven { start = 0; }
    }
    // If a selected group crosses the right edge it already carries the lookahead.
    let end = if spans_end { first_after_end } else { (first_after_end + 1).min(row_groups.len()) };
    if start == 0 && end == row_groups.len() {
        return None;
    }
    let groups = start..end;
    let bytes = row_groups[groups.clone()].iter().map(|group| group.compressed_size()).sum();
    Some(RowGroupSelection { groups, bytes, archive_bounds: (archive_first?, previous_max?) })
}

/// Validate one stored Parquet row exactly like the resident full scan. `index` is the
/// zero-based row index within the decoded subset (used for diagnostics only).
fn validate_row(
    visit: &mut impl FnMut(Json, NormalizedMarketEvent, Option<crate::historical_adapter::ArchiveProjection>) -> Result<()>,
    feed: &HistoricalFeedConfig,
    format: &str,
    row: parquet::record::Row,
    index: usize,
    validation: &mut NativeRows,
    previous: &mut Option<(u64, u64)>,
) -> Result<()> {
    let original = row.get_string(10).map_err(invalid)?;
    let json = Json::parse(original)?;
    let event = validation
        .consume(feed, &json, index)?
        .ok_or_else(|| invalid("duplicate row in sealed file"))?;
    for (position, value) in clocks(&event).into_iter().enumerate() {
        let stored = match row.get_column_iter().nth(position) {
            Some((_, parquet::record::Field::Null)) => None,
            _ => Some(row.get_long(position).map_err(invalid)?),
        };
        if stored != value {
            return Err(invalid("clock or sequence column differs from event"));
        }
    }
    for (position, value) in identity(&event).into_iter().enumerate() {
        if row.get_string(position + 5).map_err(invalid)? != value {
            return Err(invalid("market identity column differs from event"));
        }
    }
    let mut proof = None;
    if format == FORMAT {
        let optional_sequence = |index| -> Result<Option<u64>> {
            match row.get_column_iter().nth(index) {
                Some((_, parquet::record::Field::Null)) => Ok(None),
                _ => Ok(Some(
                    u64::try_from(row.get_long(index).map_err(invalid)?).map_err(invalid)?,
                )),
            }
        };
        let previous_sequence = optional_sequence(11)?;
        let last_omitted_book_sequence = optional_sequence(12)?;
        if let Some(previous_sequence) = previous_sequence {
            // The first decoded event can refer to an earlier channel or a
            // pruned row group. Replay still requires a matching producer and
            // generation already applied through that sequence.
            let predecessor_matches = previous.is_none_or(|predecessor| {
                predecessor == (event.source_generation, previous_sequence)
            });
            if !predecessor_matches
                || previous_sequence
                    .checked_add(1)
                    .is_none_or(|next| next >= event.source_sequence)
                || last_omitted_book_sequence.is_some_and(|book| {
                    book <= previous_sequence || book >= event.source_sequence
                })
            {
                return Err(invalid(
                    "projection proof does not match the adjacent stored events",
                ));
            }
            proof = Some(ArchiveProjection { previous_sequence, last_omitted_book_sequence });
        } else if last_omitted_book_sequence.is_some() {
            return Err(invalid("projection proof is missing its preceding sequence"));
        }
    }
    *previous = Some((event.source_generation, event.source_sequence));
    visit(json, event, proof)
}

pub(crate) fn visit_file(
    feed: &HistoricalFeedConfig,
    input: File,
    window: Option<(i64, i64)>,
    mut visit: impl FnMut(Json, NormalizedMarketEvent) -> Result<()>,
) -> Result<DecodeStats> {
    let window = window.map(|(start, end)| ReplayRowWindow { start, end, isolated_non_book_source: false });
    visit_file_with_stats(feed, input, window, DecodeStats::default(), |json, event, _| visit(json, event))
}

pub(crate) fn visit_file_with_stats(
    feed: &HistoricalFeedConfig,
    input: File,
    window: Option<ReplayRowWindow>,
    stats: DecodeStats,
    mut visit: impl FnMut(Json, NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    let file = SerializedFileReader::new(input).map_err(invalid)?;
    let metadata = file.metadata();
    let file_metadata = metadata.file_metadata();
    let fields = file_metadata
        .key_value_metadata()
        .ok_or_else(|| invalid("missing schema metadata"))?;
    let get = |name| {
        let mut matches = fields.iter().filter(|field| field.key == name);
        let value = matches.next().and_then(|field| field.value.as_deref());
        if matches.next().is_some() {
            return Err(invalid("duplicate schema metadata"));
        }
        value.ok_or_else(|| invalid("missing schema metadata"))
    };
    let format = get("myrmeon.schema")?;
    let expected = match format {
        FORMAT => parse_message_type(SCHEMA),
        "myrmeon-normalized-market-parquet/2" =>
            parse_message_type(&SCHEMA.replace(PROJECTION_COLUMNS, "")),
        "myrmeon-normalized-market-parquet/1" =>
            parse_message_type(&SCHEMA.replace(PROJECTION_COLUMNS, "")
                .replace("OPTIONAL INT64 occurred_at_ns", "REQUIRED INT64 occurred_at_ns")),
        _ => return Err(invalid("unsupported schema version")),
    }.map_err(invalid)?;
    if file_metadata.schema() != &expected {
        return Err(invalid("unsupported schema"));
    }
    let duplicates = get("myrmeon.duplicates_dropped")?
        .parse::<u64>()
        .map_err(invalid)?;
    let skipped = get("myrmeon.skipped_blank_lines")?
        .parse::<u64>()
        .map_err(invalid)?;
    let takeovers = fields
        .iter()
        .find(|field| field.key == "myrmeon.depth_takeovers")
        .and_then(|field| field.value.as_deref())
        .map(|value| -> Result<Vec<crate::historical_adapter::RawDepthTakeover>> {
            let rows = Json::parse(value)?;
            rows.as_array()
                .ok_or_else(|| invalid("invalid depth-takeover metadata"))?
                .iter()
                .map(crate::historical_adapter::RawDepthTakeover::from_json)
                .collect()
        })
        .transpose()?
        .unwrap_or_default();
    let selection = window.and_then(|mut window| {
        window.isolated_non_book_source &= takeovers.is_empty();
        select_row_groups(metadata, window)
    });
    let mut validation = NativeRows::with_stats(stats);
    let mut previous = None;
    let decoded_rows: u64;
    match &selection {
        Some(selection) => {
            let mut row_index = 0usize;
            for group in selection.groups.clone() {
                let reader = file.get_row_group(group).map_err(invalid)?;
                for row in reader.get_row_iter(None).map_err(invalid)? {
                    let row = row.map_err(invalid)?;
                    validate_row(&mut visit, feed, format, row, row_index, &mut validation, &mut previous)?;
                    row_index += 1;
                }
            }
            decoded_rows = row_index as u64;
        }
        None => {
            for (index, row) in file.get_row_iter(None).map_err(invalid)?.enumerate() {
                let row = row.map_err(invalid)?;
                validate_row(&mut visit, feed, format, row, index, &mut validation, &mut previous)?;
            }
            decoded_rows = validation.stats.input_rows_total;
        }
    }
    let footer_rows = file_metadata.num_rows() as u64;
    let total_groups = metadata.num_row_groups() as u64;
    let decoded_groups = selection.as_ref().map_or(total_groups, |selection| selection.groups.len() as u64);
    let decoded_bytes = selection.as_ref().map_or_else(
        || metadata.row_groups().iter().map(|group| group.compressed_size()).sum::<i64>(),
        |selection| selection.bytes,
    );
    let decoded_bytes = u64::try_from(decoded_bytes)
        .map_err(|_| invalid("invalid row-group byte accounting"))?;
    let mut stats = validation.stats;
    stats.decoded_rows = decoded_rows;
    stats.row_groups_total = Some(total_groups);
    stats.row_groups_decoded = Some(decoded_groups);
    stats.rows_total_in_file = Some(footer_rows);
    stats.bytes_decoded = Some(decoded_bytes);
    if let Some(selection) = selection {
        if decoded_rows > footer_rows {
            return Err(invalid("decoded row count exceeds the footer"));
        }
        stats.decoding_scope = Some(match (selection.groups.start > 0, selection.groups.end < metadata.num_row_groups()) {
            (true, true) => "PRUNED_LEADING_AND_TRAILING_ROW_GROUPS",
            (true, false) => "PRUNED_LEADING_ROW_GROUPS",
            _ => "PRUNED_TRAILING_ROW_GROUPS",
        }.into());
        stats.archive_bounds = Some(selection.archive_bounds);
        stats.input_rows_total = decoded_rows
            .checked_add(duplicates)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| invalid("invalid accounting metadata"))?;
    } else {
        if stats.input_rows_total != footer_rows {
            return Err(invalid("row count differs from footer"));
        }
        stats.input_rows_total = stats
            .input_rows_total
            .checked_add(duplicates)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| invalid("invalid accounting metadata"))?;
    }
    stats.duplicates_dropped = duplicates;
    stats.skipped_blank_lines = skipped;
    stats.takeovers = takeovers;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market_adapter::{BinanceWireAdapter, WireSource};
    use myrmeon_core::{market::MarketDataAdapter, wire_capabilities::WireProtocol};

    #[test]
    fn parquet_keeps_unknown_venue_time_and_the_independent_receipt_and_visibility_clocks() {
        let source = WireSource::Fixture {
            lines: vec![r#"{"u":42,"b":"100","B":"2","a":"101","A":"1"}"#.into()],
            index: 0,
        };
        let mut adapter = BinanceWireAdapter::new(WireProtocol::BinanceSpot,"BTCUSDT","fixture",1,source,0,1).unwrap();
        let mut event = adapter.next_event().unwrap().unwrap();
        assert_eq!(event.occurred_at_ns, None);
        event.received_at_ns = 20;
        event.available_at_ns = 24;
        let path = std::env::temp_dir().join(format!("myrmeon-quote-{:x}.jsonl", getrandom::u64().unwrap()));
        let output = path.with_extension("parquet");
        fs::write(&path, event.to_json().canonical_bytes()).unwrap();
        let mut feed = HistoricalFeedConfig {
            path: path.clone(), format: HistoricalFormat::NormalizedMarketEventJsonl,
            binding: event.binding.clone(), provenance: event.provenance.clone(),
            rules_version: event.rules_version.clone(), dataset_instrument: None, expected_evidence_origin: None,
        };
        normalize(&feed, false, &output).unwrap();
        feed.path = output.clone();
        feed.format = HistoricalFormat::NormalizedMarketEventParquet;
        let mut rows = Vec::new();
        visit(&feed, |_, restored| { rows.push(restored); Ok(()) }).unwrap();
        assert_eq!(rows, [event]);
        fs::remove_file(path).unwrap();
        fs::remove_file(output).unwrap();
    }

    /// T14 C1: with exact writer-emitted `available_at_ns` row-group statistics, a windowed
    /// replay decodes only the row groups through the window (plus the boundary/lookahead
    /// group) and reports `decoded_rows`/group and byte accounting. The decoded event prefix
    /// is identical to the full-recording scan; when the statistics are unusable the reader
    /// falls back to the sequential full scan (covered by `visit` in the test above).
    #[test]
    fn round9_task14_parquet_row_group_pruning_decodes_only_through_the_window() {
        assert_parquet_pruning(5_000, 0, 2_000, false, false, 0..4_096, "PRUNED_TRAILING_ROW_GROUPS");
    }

    #[test]
    fn round9_task14_parquet_isolated_source_prunes_both_edges_with_lookahead() {
        assert_parquet_pruning(13_000, 8_500, 8_530, true, false, 4_096..12_288, "PRUNED_LEADING_AND_TRAILING_ROW_GROUPS");
    }

    #[test]
    fn f1_parquet_retains_earlier_higher_generation_for_isolated_window() {
        assert_parquet_pruning(13_000, 8_500, 8_530, true, true, 0..12_288, "PRUNED_TRAILING_ROW_GROUPS");
    }

    #[test]
    fn round9_task14_parquet_missing_statistics_falls_back_to_full_decode() {
        use parquet::file::properties::EnabledStatistics;
        let source = WireSource::Fixture {
            lines: (1..=3).map(|id| format!(r#"{{"u":{id},"b":"100","B":"2","a":"101","A":"1"}}"#)).collect(),
            index: 0,
        };
        let mut adapter = BinanceWireAdapter::new(WireProtocol::BinanceSpot, "BTCUSDT", "fixture", 1, source, 0, 1).unwrap();
        let path = std::env::temp_dir().join(format!("myrmeon-no-stats-{:016x}.parquet", getrandom::u64().unwrap()));
        let mut writer = SerializedFileWriter::new(File::create(&path).unwrap(),
            Arc::new(parse_message_type(SCHEMA).unwrap()),
            Arc::new(WriterProperties::builder().set_statistics_enabled(EnabledStatistics::None).build())).unwrap();
        let mut events = Vec::new();
        for at in 1..=3 {
            let mut event = adapter.next_event().unwrap().unwrap();
            event.received_at_ns = at;
            event.available_at_ns = at;
            write_group(&mut writer, &[RowToWrite { json: event.to_json().canonical_string(), event: event.clone(), projection: None }]).unwrap();
            events.push(event);
        }
        for (key, value) in [
            ("myrmeon.schema", FORMAT),
            ("myrmeon.duplicates_dropped", "0"),
            ("myrmeon.skipped_blank_lines", "0"),
        ] {
            writer.append_key_value_metadata(KeyValue::new(key.into(), Some(value.into())));
        }
        writer.close().unwrap();
        let first = &events[0];
        let feed = HistoricalFeedConfig {
            path: path.clone(), format: HistoricalFormat::NormalizedMarketEventParquet,
            binding: first.binding.clone(), provenance: first.provenance.clone(), rules_version: first.rules_version.clone(),
            dataset_instrument: None, expected_evidence_origin: None,
        };
        let mut rows = Vec::new();
        let stats = visit_file_with_stats(&feed, File::open(&path).unwrap(),
            Some(ReplayRowWindow { start: 3, end: 3, isolated_non_book_source: true }),
            DecodeStats::default(), |_, event, _| { rows.push(event); Ok(()) }).unwrap();
        assert_eq!(stats.row_groups_total, Some(3));
        assert_eq!(stats.row_groups_decoded, Some(3));
        assert_eq!(stats.decoding_scope, None);
        assert_eq!(rows, events);
        fs::remove_file(path).unwrap();
    }
    fn assert_parquet_pruning(
        len: usize,
        first_row: usize,
        last_row: usize,
        isolated_non_book_source: bool,
        late_older_generation: bool,
        decoded: std::ops::Range<usize>,
        scope: &str,
    ) {
        use myrmeon_core::time::TimelineId;
        let timeline = TimelineId::new("task14-parquet").unwrap();
        let fixture_lines: Vec<String> = (1..=len as u64)
            .map(|update| format!(r#"{{"u":{update},"b":"100","B":"2","a":"101","A":"1"}}"#))
            .collect();
        let source = WireSource::Fixture { lines: fixture_lines, index: 0 };
        let mut adapter =
            BinanceWireAdapter::new(WireProtocol::BinanceSpot, "BTCUSDT", "data:task14:read", 1, source, 0, 1).unwrap();
        let directory = std::env::temp_dir().join(format!(
            "myrmeon-task14-parquet-{:016x}",
            getrandom::u64().unwrap()
        ));
        fs::create_dir_all(&directory).unwrap();
        let jsonl = directory.join("native.jsonl");
        let output = directory.join("native.parquet");
        let mut binding = None;
        let mut text = String::new();
        let mut first_provenance = None;
        let mut first_rules = None;
        for index in 0..len as i64 {
            let mut event = adapter.next_event().unwrap().unwrap();
            if late_older_generation && index == 0 {
                event.source_generation = 2;
            }
            event.received_at_ns = 1_000_000 + index * 1_000;
            event.available_at_ns = event.received_at_ns;
            first_provenance.get_or_insert_with(|| event.provenance.clone());
            first_rules.get_or_insert_with(|| event.rules_version.clone());
            binding.get_or_insert_with(|| event.binding.clone());
            text.push_str(&event.to_json().canonical_string());
            text.push('\n');
        }
        fs::write(&jsonl, text).unwrap();
        let mut feed = HistoricalFeedConfig {
            path: jsonl,
            format: HistoricalFormat::NormalizedMarketEventJsonl,
            binding: binding.expect("fixture binding"),
            provenance: first_provenance.expect("fixture provenance"),
            rules_version: first_rules.expect("fixture rules"),
            dataset_instrument: None,
            expected_evidence_origin: None,
        };
        normalize(&feed, false, &output).unwrap();
        feed.path = output.clone();
        feed.format = HistoricalFormat::NormalizedMarketEventParquet;
        let file_size = fs::metadata(&output).unwrap().len();
        let mut full = Vec::new();
        let full_stats = visit(&feed, |_, event| { full.push(event); Ok(()) }).unwrap();
        let groups = len.div_ceil(MAX_GROUP_ROWS) as u64;
        assert_eq!(full.len(), len);
        assert_eq!(full_stats.decoded_rows, len as u64);
        assert_eq!(full_stats.decoding_scope, None);
        assert_eq!(full_stats.row_groups_total, Some(groups));
        assert_eq!(full_stats.row_groups_decoded, Some(groups));
        let window = ReplayRowWindow {
            start: full[first_row].available_at_ns,
            end: full[last_row].available_at_ns,
            isolated_non_book_source,
        };
        let mut pruned = Vec::new();
        let stats = visit_file_with_stats(&feed, File::open(&output).unwrap(), Some(window), DecodeStats::default(), |_, event, _| {
            pruned.push(event);
            Ok(())
        }).unwrap();
        let expected_rows = decoded.len() as u64;
        assert_eq!(stats.decoding_scope.as_deref(), Some(scope));
        assert_eq!(stats.row_groups_total, Some(groups));
        assert_eq!(stats.row_groups_decoded, Some(decoded.len().div_ceil(MAX_GROUP_ROWS) as u64));
        assert_eq!(stats.decoded_rows, expected_rows);
        assert_eq!(stats.rows_total_in_file, Some(len as u64));
        assert_eq!(stats.input_rows_total, expected_rows);
        assert_eq!(pruned, full[decoded].to_vec());
        let decoded_bytes = stats.bytes_decoded.expect("decoded byte accounting");
        assert!(decoded_bytes < file_size, "decoded bytes {decoded_bytes} must be below the file size {file_size}");
        fs::remove_dir_all(&directory).unwrap();
    }
}
