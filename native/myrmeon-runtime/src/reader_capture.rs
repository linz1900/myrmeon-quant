//! Event-driven, read-only Reader observations. No timer, polling, strategy or order authority.
//! In-flight counts describe receipts. Terminal counts come from the Raw session readback.
use crate::{jsonutil, market_adapter::{RawArchiveReport, RawReadBoundary}};
use myrmeon_core::{json::Json, market::{NormalizedMarketEvent, QualityStatus}};
use std::{collections::{BTreeMap, VecDeque}, path::Path, sync::mpsc::{sync_channel, SyncSender}, thread::JoinHandle, time::{Duration, Instant}};

const RECENT_BOUNDARY_KEEP: usize = 128;

pub(super) struct Capture {
    state: Json,
    channels: BTreeMap<String, u64>,
    events: u64,
    gaps: u64,
    last_emit: Instant,
    sender: Option<SyncSender<Json>>,
    writer: Option<JoinHandle<()>>,
    ended: bool,
}

impl Capture {
    pub(super) fn start(directory: &Path, archive_name: &str, venue: &str, instrument: &str, mode: &str, feed: &str,
        boundary: Option<RawReadBoundary>) -> Self {
        let id = archive_name.trim_start_matches("raw-market-").trim_end_matches(".jsonl.zst");
        let path = directory.join(format!("capture-{id}.json"));
        let (sender, receiver) = sync_channel::<Json>(8);
        let writer = std::thread::spawn(move || {
            let mut points = VecDeque::<(i64, u64)>::new();
            for mut state in receiver {
                if let Some(boundary) = &boundary {
                    let bytes = boundary.bytes();
                    let observed = jsonutil::now_ns();
                    if points.back().is_some_and(|(previous, _)| observed < *previous) {
                        points.clear();
                    }
                    if points.back().is_none_or(|(previous, _)| observed.saturating_sub(*previous) >= 1_000_000_000) {
                        if points.len() == RECENT_BOUNDARY_KEEP {
                            points.pop_front();
                        }
                        points.push_back((observed, bytes));
                    }
                    let rows = points.iter().map(|&(at, offset)| {
                        Json::array(vec![Json::int(at), Json::int(offset as i64)])
                    }).collect();
                    state = state.set("recent_raw", Json::object()
                        .set("session", Json::str(&boundary.session))
                        .set("observed_at_ns", Json::int(observed))
                        .set("written_bytes", Json::int(bytes as i64))
                        .set("offsets", Json::array(rows)));
                }
                // Atomic replacement avoids exposing partial JSON to UI refreshes.
                if let Err(error) = jsonutil::save_durable(&path, &state) {
                    eprintln!("reader capture observation unavailable: {error}");
                }
            }
        });
        let now = jsonutil::now_ns();
        let state = Json::object()
            .set("schema", Json::str("myrmeon-market-capture/1"))
            .set("capture_id", Json::str(id))
            .set("archive_file", Json::str(archive_name))
            .set("venue", Json::str(venue)).set("instrument", Json::str(instrument))
            .set("mode", Json::str(mode)).set("feed", Json::str(feed))
            .set("pid", Json::int(std::process::id() as i64))
            .set("started_at_ns", Json::int(now)).set("observed_at_ns", Json::int(now))
            .set("phase", Json::str("STARTING"))
            .set("counter_source", Json::str("RECEIVED"))
            .set("events", Json::int(0)).set("channels", Json::object())
            .set("source_gaps", Json::int(0)).set("reconnects", Json::int(0));
        let mut capture = Self { state, channels: BTreeMap::new(), events: 0, gaps: 0,
            last_emit: Instant::now(), sender: Some(sender), writer: Some(writer), ended: false };
        capture.emit(true);
        capture
    }

    fn emit(&mut self, force: bool) {
        if !force && self.last_emit.elapsed() < Duration::from_millis(250) { return; }
        self.last_emit = Instant::now();
        let mut channels = Json::object();
        for (key, count) in &self.channels { channels = channels.set(key, Json::int(*count as i64)); }
        self.state = self.state.clone().set("channels", channels)
            .set("events", Json::int(self.events as i64))
            .set("source_gaps", Json::int(self.gaps as i64))
            .set("observed_at_ns", Json::int(jsonutil::now_ns()));
        if let Some(sender) = &self.sender {
            if force { let _ = sender.send(self.state.clone()); }
            else { let _ = sender.try_send(self.state.clone()); }
        }
    }

    pub(super) fn event(&mut self, event: &NormalizedMarketEvent, gaps: u64, reconnects: u64) {
        self.events += 1;
        *self.channels.entry(event.kind.as_str().to_owned()).or_default() += 1;
        self.gaps = self.gaps.max(gaps);
        let gap = event.continuity.status == QualityStatus::Gap;
        self.state = self.state.clone()
            .set("phase", Json::str(if gap { "INTERRUPTED" } else { "COLLECTING" }))
            .set("last_received_at_ns", Json::int(jsonutil::now_ns()))
            .set("reconnects", Json::int(reconnects as i64));
        if let Some(at) = event.occurred_at_ns {
            let latest = self.state.int_field("last_market_at_ns").unwrap_or(at).max(at);
            self.state = self.state.clone().set("last_market_at_ns", Json::int(latest));
        }
        self.emit(false);
    }

    pub(super) fn legacy(&mut self) {
        self.events += 1;
        *self.channels.entry("CUT".into()).or_default() += 1;
        self.state = self.state.clone().set("phase", Json::str("COLLECTING"))
            .set("last_received_at_ns", Json::int(jsonutil::now_ns()));
        self.emit(false);
    }

    pub(super) fn quality(&mut self, execution_ok: bool, dataset_quality: &str) {
        self.state = self.state.clone()
            .set("execution_ok", Json::Bool(execution_ok))
            .set("dataset_quality", Json::str(dataset_quality));
    }

    pub(super) fn finalizing(&mut self) {
        self.state = self.state.clone().set("phase", Json::str("FINALIZING"));
        self.emit(true);
    }

    pub(super) fn finish(&mut self, archive: &RawArchiveReport, gaps: u64, reconnects: u64, error: Option<String>) {
        self.gaps = gaps;
        if let Some(readback) = &archive.readback {
            self.channels.clone_from(&readback.market_channels);
            self.events = self.channels.values().sum();
            self.state = self.state.clone()
                .set("counter_source", Json::str("RAW_READBACK"))
                .set("data_ready", Json::Bool(archive.complete() && readback.qualifying_events > 0));
        }
        self.state = self.state.clone()
            .set("phase", Json::str(if error.is_some() { "FAILED" } else { "ENDED" }))
            .set("ended_at_ns", Json::int(jsonutil::now_ns()))
            .set("reconnects", Json::int(reconnects as i64))
            .set("archive", archive.to_json())
            .set("error", error.map(Json::str).unwrap_or(Json::Null));
        self.ended = true;
        self.emit(true);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if !self.ended {
            self.state = self.state.clone().set("phase", Json::str("FAILED"))
                .set("ended_at_ns", Json::int(jsonutil::now_ns()))
                .set("error", Json::str("Reader exited before archive verification; inspect native fault observations"));
            self.emit(true);
        }
        self.sender.take();
        if let Some(writer) = self.writer.take() { let _ = writer.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_failure_does_not_claim_archive_verification() {
        let dir = std::env::temp_dir().join(format!("capture-observation-{}", crate::market_adapter::new_raw_session()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut capture = Capture::start(&dir, "raw-market-test.jsonl.zst", "binance-spot", "BTCUSDT", "legacy", "fixture", None);
            capture.legacy();
        }
        let state = jsonutil::load(&dir.join("capture-test.json")).unwrap();
        assert_eq!(state.str_field("phase").unwrap(), "FAILED");
        assert_eq!(state.int_field("events").unwrap(), 1);
        assert!(state.get("archive").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn capture_terminal_preserves_real_readback() {
        let dir = std::env::temp_dir().join(format!("capture-observation-{}", crate::market_adapter::new_raw_session()));
        std::fs::create_dir_all(&dir).unwrap();
        let archive = crate::market_adapter::RawArchive::spawn(dir.join("raw-market-test.jsonl.zst"), 1).unwrap();
        let report = archive.finish();
        assert!(report.complete());
        {
            let mut capture = Capture::start(&dir, "raw-market-test.jsonl.zst", "binance-spot", "BTCUSDT", "wire", "fixture", None);
            capture.finalizing();
            capture.finish(&report, 0, 0, None);
        }
        let state = jsonutil::load(&dir.join("capture-test.json")).unwrap();
        assert_eq!(state.str_field("phase").unwrap(), "ENDED");
        assert_eq!(state.get("archive").unwrap(), &report.to_json());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
