//! Opt-in component replay peak RSS measurement on generated normalized JSONL.
#![cfg(windows)]

use myrmeon_core::{ids::Mode, time::{LogicalTime, TimelineId}};
use myrmeon_runtime::{
    backtest::{run_plan, BacktestConfig, PlanDriverBoundary, PlanExecutionModel},
    historical_adapter::{HistoricalFormat, LoadedHistoricalAdapter},
};
use std::{fs, io::{BufWriter, Write}, path::{Path, PathBuf}, process::Command, time::Instant};

const FIXTURE: &str = "MYRMEON_ROUND9_COMPONENT_PROBE_FIXTURE";
const ROWS: &str = "MYRMEON_ROUND9_COMPONENT_PROBE_ROWS";
const TEST: &str = "round9_component_peak_working_set";
const ORIGIN: i64 = 1_700_000_000_000_000_000;
const STEP: i64 = 10_000_000;

fn config() -> BacktestConfig {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    BacktestConfig::load(&root.join("evidence/mc-replay/configs/mc-a-zero-component.json")).unwrap()
}

#[repr(C)]
struct ProcessMemoryCounters {
    size: u32,
    faults: u32,
    peak_working_set: usize,
    working_set: usize,
    peak_paged_pool: usize,
    paged_pool: usize,
    peak_nonpaged_pool: usize,
    nonpaged_pool: usize,
    pagefile: usize,
    peak_pagefile: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut std::ffi::c_void,
        counters: *mut ProcessMemoryCounters,
        size: u32,
    ) -> i32;
}

fn peak_working_set() -> usize {
    let mut counters: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
    counters.size = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.size) }, 0);
    counters.peak_working_set
}

struct Fixtures(PathBuf);

impl Drop for Fixtures {
    fn drop(&mut self) {
        for rows in [50_000, 500_000] {
            let _ = fs::remove_file(self.0.join(format!("{rows}.jsonl")));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
#[ignore = "generates two large archives and samples peak working set in a fresh process"]
fn round9_component_peak_working_set() {
    let mut config = config();
    if let Some(path) = std::env::var_os(FIXTURE) {
        let path = PathBuf::from(path);
        let rows: i64 = std::env::var(ROWS).unwrap().parse().unwrap();
        let center = ORIGIN + (rows / 2) * STEP;
        config.research_window = Some((center, center + 20 * STEP));
        config.warmup_start_ns = Some(center - 20 * STEP);
        config.runs = 1;
        config.historical_feeds[0].format = HistoricalFormat::NormalizedMarketEventJsonl;
        config.historical_feeds[0].path = path.clone();
        let start = Instant::now();
        let summary = run_plan(&config, Mode::Backtest, PlanExecutionModel::NoExecution, PlanDriverBoundary::Backtest).unwrap();
        assert_eq!(summary.report.get("input").unwrap().int_field("stream_events").unwrap(), 41);
        println!("T14_RSS rows={rows} physical_bytes={} selected=41 elapsed_ns={} peak_working_set_bytes={} pid={}",
            fs::metadata(path).unwrap().len(), start.elapsed().as_nanos(), peak_working_set(), std::process::id());
        return;
    }

    let timeline = TimelineId::new(config.timeline).unwrap();
    let adapter = LoadedHistoricalAdapter::load(config.historical_feeds.remove(0), &timeline, 0).unwrap();
    let mut seed = adapter.events().first().unwrap().clone();
    let directory = Fixtures(std::env::temp_dir().join(format!("myrmeon-task14-probe-{:016x}", getrandom::u64().unwrap())));
    fs::create_dir(&directory.0).unwrap();
    for rows in [50_000, 500_000] {
        let path = directory.0.join(format!("{rows}.jsonl"));
        let mut file = BufWriter::new(fs::File::create(&path).unwrap());
        for index in 0..rows {
            let timestamp = ORIGIN + index * STEP;
            seed.occurred_at_ns = Some(timestamp);
            seed.received_at_ns = timestamp;
            seed.available_at_ns = timestamp;
            seed.logical_time = LogicalTime::new(timeline.clone(), timestamp);
            seed.source_sequence = index as u64 + 1;
            seed.native_occurrence_id = format!("rss:{index}");
            file.write_all(&seed.to_json().canonical_bytes()).unwrap();
            file.write_all(b"\n").unwrap();
        }
        file.flush().unwrap();
        drop(file);
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(FIXTURE, &path)
            .env(ROWS, rows.to_string())
            .status().unwrap();
        assert!(status.success());
    }
}
