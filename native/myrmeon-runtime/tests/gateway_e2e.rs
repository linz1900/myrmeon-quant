//! End-to-end transport evidence harness (Gateway task).
//!
//! This is a *small harness*, not a replacement for the Trading Service: it owns the
//! service-side wiring (single Economic Core turn + Gateway actual writer + venue
//! adapter) and drives **real** binaries over isolated loopback ports:
//!
//! * `51101` — `myrmeon-sim-venue`, the independent simulated venue process;
//! * `51102` — `myrmeon-journal` (optional but on when PostgreSQL is reachable);
//! * `51103` — the harness service-side listener accepting the real `myrmeon-reader`.
//!
//! Private run state lives under `evidence/gateway/run/e2e-<tag>/`; the evidence report
//! is written to `evidence/gateway/e2e-harness/`.
//!
//! The venue is configured with `reject_first_orders: 1` (controlled canary in
//! `venue.rs`), so order #1 is a real exchange `REJECTED` *after* a real send and order
//! #2 is a real fill. The harness proves:
//!
//! 1. every actual send produced a `WRITER_STARTED` + `HANDED_OFF` pair;
//! 2. every installed transport fact produced a real `TRANSPORT_INSTALLED` domain event
//!    in the Economic Core (and in the Journal when enabled);
//! 3. the `REJECTED` order still has both transport facts even when the venue report
//!    races the local writer return (the early-report-safe path; one fact may be
//!    installed after `ORDER_TERMINAL` and still must not be dropped);
//! 4. the query/cancel stubs answer over the same framed venue connection.
//!
//! The test is opt-in (`MYRMEON_GATEWAY_E2E=1`): it binds fixed evidence ports and spawns
//! real processes, so it must not race a parallel binary run in the shared tree.
//!
//! ```text
//! cargo build -p myrmeon-runtime --bins
//! set MYRMEON_GATEWAY_E2E=1
//! cargo test -p myrmeon-runtime --test gateway_e2e -- --nocapture
//! ```

use myrmeon_core::core::{descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig};
use myrmeon_core::event::{
    Action, DomainEvent, DomainEventType, JournalAck, MarketCut, TransportFact, TransportKind,
    VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalOrderId,
    LogicalRunId, Mode, Product, ScopeId, SendAttemptId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};
use myrmeon_platform::ipc::{
    bind, handshake_client, handshake_server, read_frame, set_timeouts, write_frame, PeerRole,
};
use myrmeon_runtime::adapter::{VenueAdapter, VenueAdapterConfig, VenueAdapterEvent};
use myrmeon_runtime::gateway::{GatewayEvent, GatewayWriter, GatewayWriterConfig, VenueTransport};
use myrmeon_runtime::jsonutil;
use myrmeon_runtime::protocol;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VENUE_ADDR: &str = "127.0.0.1:51101";
const JOURNAL_ADDR: &str = "127.0.0.1:51102";
const SERVICE_ADDR: &str = "127.0.0.1:51103";
const IPC_TOKEN: &str = "gateway-e2e-ipc-token-0001";
const VENUE_TOKEN: &str = "gateway-e2e-venue-token-0001";
const JOURNAL_TOKEN: &str = "gateway-e2e-journal-token-0001";

fn e2e_skipped() -> bool {
    // Opt-in only: the harness binds fixed evidence ports, spawns real processes and
    // writes to PostgreSQL, so it must not race a parallel binary run in the shared tree.
    match std::env::var("MYRMEON_GATEWAY_E2E") {
        Ok(value) => {
            let value = value.trim().to_ascii_lowercase();
            !(value == "1" || value == "true" || value == "yes" || value == "run")
        }
        Err(_) => true,
    }
}

fn journal_enabled() -> bool {
    match std::env::var("MYRMEON_GATEWAY_E2E_JOURNAL") {
        Ok(value) => {
            let value = value.trim().to_ascii_lowercase();
            !(value == "0" || value == "false" || value == "skip")
        }
        Err(_) => true,
    }
}

fn candidate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("native dir")
        .parent()
        .expect("candidate root")
        .to_path_buf()
}

/// Candidate directories that may contain the plain `<target>/<profile>` binaries.
fn bin_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("MYRMEON_GATEWAY_BIN_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
        let target = PathBuf::from(target);
        dirs.push(target.join("debug"));
        dirs.push(target.join("release"));
    }
    if let Ok(exe) = std::env::current_exe() {
        // Normally <target>/deps/<test>.exe; some sandboxes report the test binary from
        // a nested artifact directory, so walk a few ancestors and also probe their
        // `debug`/`release` siblings.
        let mut cursor: Option<&Path> = exe.parent();
        for _ in 0..6 {
            let Some(dir) = cursor else { break };
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("debug"));
            dirs.push(dir.join("release"));
            cursor = dir.parent();
        }
    }
    let workspace_target = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|native| native.join("target"))
        .unwrap_or_default();
    dirs.push(workspace_target.join("debug"));
    dirs.push(workspace_target.join("release"));
    dirs
}

fn find_bin(name: &str) -> Option<PathBuf> {
    for dir in bin_search_dirs() {
        for candidate in [format!("{name}.exe"), name.to_string()] {
            let path = dir.join(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

struct RunTag(String);

impl RunTag {
    fn new() -> RunTag {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        RunTag(format!("{:x}{:x}", std::process::id(), nanos % 0x100_0000))
    }

    fn short(&self) -> &str {
        &self.0
    }
}

struct ProcGuard {
    children: Vec<(String, Child)>,
}

impl ProcGuard {
    fn new() -> ProcGuard {
        ProcGuard { children: vec![] }
    }

    fn spawn(&mut self, name: &str, exe: &Path, config: &Path, logs: &Path) -> Result<(), String> {
        std::fs::create_dir_all(logs).map_err(|e| format!("{name} log dir: {e}"))?;
        let out = std::fs::File::create(logs.join(format!("{name}.out")))
            .map_err(|e| format!("{name} stdout: {e}"))?;
        let err = std::fs::File::create(logs.join(format!("{name}.err")))
            .map_err(|e| format!("{name} stderr: {e}"))?;
        let child = Command::new(exe)
            .arg("--config")
            .arg(config)
            .current_dir(candidate_root())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .spawn()
            .map_err(|e| format!("spawn {name}: {e}"))?;
        self.children.push((name.to_string(), child));
        Ok(())
    }

    fn alive(&mut self, name: &str) -> bool {
        self.children
            .iter_mut()
            .find(|(proc_name, _)| proc_name == name)
            .map(|(_, child)| matches!(child.try_wait(), Ok(None)))
            .unwrap_or(false)
    }

    fn kill_all(&mut self) {
        for (_, child) in self.children.iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.children.clear();
    }
}

fn wait_ready(
    processes: &mut ProcGuard,
    name: &str,
    run_dir: &Path,
    ready_file: &Path,
    timeout: Duration,
) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if ready_file.is_file() {
            return Ok(());
        }
        if !processes.alive(name) {
            let stderr = std::fs::read_to_string(run_dir.join("logs").join(format!("{name}.err")))
                .unwrap_or_default();
            return Err(format!(
                "{name} exited before becoming READY; stderr: {stderr}"
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("{name} not READY after {timeout:?}"))
}

enum HarnessEvent {
    Cut(MarketCut),
    Venue(VenueAdapterEvent),
    Gateway(GatewayEvent),
}

#[derive(Default, Clone)]
struct Trail {
    client_order_id: String,
    logical_order_id: Option<LogicalOrderId>,
    attempt_id: Option<SendAttemptId>,
    facts: Vec<TransportFact>,
    reports: Vec<VenueReport>,
    transport_installed: Vec<DomainEvent>,
    terminal: Option<DomainEvent>,
    state: String,
    writer_started: bool,
    handed_off: bool,
}

struct JournalLink {
    stream: TcpStream,
    stream_id: String,
    epoch: u64,
    acks: Vec<JournalAck>,
    failures: Vec<String>,
}

impl JournalLink {
    fn connect(boot: &str) -> Result<JournalLink, String> {
        let mut stream =
            TcpStream::connect(JOURNAL_ADDR).map_err(|e| format!("journal connect: {e}"))?;
        set_timeouts(&stream, 10_000, 10_000).map_err(|e| format!("journal socket: {e}"))?;
        handshake_client(
            &mut stream,
            PeerRole::Journal,
            JOURNAL_TOKEN,
            boot,
            "gateway-e2e-harness",
        )
        .map_err(|e| format!("journal handshake: {e}"))?;
        Ok(JournalLink {
            stream,
            stream_id: String::new(),
            epoch: 1,
            acks: Vec::new(),
            failures: Vec::new(),
        })
    }

    fn append(&mut self, stream_id: &str, events: &[DomainEvent]) {
        if events.is_empty() {
            return;
        }
        self.stream_id = stream_id.to_string();
        self.epoch = events[0].stream_epoch;
        let message = protocol::journal_append(stream_id, self.epoch, events);
        if let Err(err) = write_frame(&mut self.stream, &message) {
            self.failures.push(format!("journal append write: {err}"));
            return;
        }
        match read_frame(&mut self.stream) {
            Ok(value) => match protocol::journal_ack_from(&value) {
                Ok(ack) => self.acks.push(ack),
                Err(_) => self.failures.push(format!(
                    "journal reply was not an ack: {}",
                    value.canonical_string()
                )),
            },
            Err(err) => self.failures.push(format!("journal ack read: {err}")),
        }
    }

    fn last_ack(&self) -> Option<&JournalAck> {
        self.acks.last()
    }

    fn durable_prefix(&self) -> u64 {
        self.last_ack().map(|ack| ack.durable_prefix).unwrap_or(0)
    }
}

struct E2e {
    core: EconomicCore,
    timeline: TimelineId,
    clock: AuthorityClockHandle,
    strategy: StrategyId,
    logical_run: LogicalRunId,
    gateway: Option<GatewayWriter>,
    adapter: Option<VenueAdapter>,
    trails: Vec<Trail>,
    events: Vec<DomainEvent>,
    errors: Vec<String>,
    last_cut_seq: u64,
    journal: Option<JournalLink>,
    journal_stream_id: String,
}

impl E2e {
    fn new(tag: &str) -> E2e {
        let timeline = TimelineId::new(format!("gateway-e2e-timeline-{tag}")).unwrap();
        let risk_domain = format!("gateway-e2e-risk-{tag}");
        let domain_id = format!("gateway-e2e-domain-{tag}");
        let logical_run = format!("gateway-e2e-run-{tag}");
        let descriptor = descriptor_for(
            &domain_id,
            &risk_domain,
            Mode::Paper,
            "sim",
            "gateway-e2e-acct",
            "BTCUSDT",
            Product::Spot,
            &["BTC", "USDT"],
        )
        .unwrap();
        let config = EconomicCoreConfig {
            descriptor,
            base: AssetId::new("BTC").unwrap(),
            quote: AssetId::new("USDT").unwrap(),
            fee_bps: Bps(10),
            limits: RiskLimits {
                max_order_notional: Cash::parse("10000").unwrap(),
                min_order_notional: Cash::parse("0.5").unwrap(),
                max_in_flight_notional: Cash::parse("20000").unwrap(),
                max_open_orders: 16,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(Cash::parse("10000").unwrap()),
            // Client order ids have a 36-char bound: keep the namespace short.
            client_namespace: format!("gwe2e{}", &tag[..tag.len().min(8)]),
            logical_run: LogicalRunId::new(logical_run.clone()).unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(
            &AssetId::new("USDT").unwrap(),
            Cash::parse("10000").unwrap(),
        )
        .unwrap();
        core.install_balance(&AssetId::new("BTC").unwrap(), Cash::parse("5").unwrap())
            .unwrap();
        let strategy = StrategyId::new("gateway-e2e-strategy").unwrap();
        core.allocate(
            &strategy,
            &AssetId::new("USDT").unwrap(),
            Cash::parse("6000").unwrap(),
        )
        .unwrap();
        core.allocate_inventory(
            &strategy,
            &AssetId::new("BTC").unwrap(),
            Cash::parse("1").unwrap(),
            Cash::parse("100").unwrap(),
        )
        .unwrap();
        E2e {
            core,
            timeline,
            clock: AuthorityClockHandle::new(format!("boot-gateway-e2e-{tag}")),
            strategy,
            logical_run: LogicalRunId::new(logical_run).unwrap(),
            gateway: None,
            adapter: None,
            trails: Vec::new(),
            events: Vec::new(),
            errors: Vec::new(),
            last_cut_seq: 0,
            journal: None,
            journal_stream_id: format!("domain:{risk_domain}"),
        }
    }

    fn start(
        &mut self,
        tx: mpsc::Sender<HarnessEvent>,
        fact_log: PathBuf,
        latency_log: PathBuf,
    ) {
        let adapter = self.adapter.as_ref().expect("venue adapter");
        let transport: std::sync::Arc<dyn VenueTransport> = adapter.transport();
        let mut config = GatewayWriterConfig::new(
            format!("gw-e2e-{}", std::process::id()),
            Mode::Paper,
            "gateway-e2e-acct",
            VENUE_ADDR,
        );
        config.rate_capacity = 100;
        config.rate_refill_per_second = 100;
        config.initial_auth_generation = self.core.auth_generation();
        config.fact_log_path = Some(fact_log);
        config.latency_path = Some(latency_log);
        let gateway = GatewayWriter::spawn(
            config,
            transport,
            self.clock.clone(),
            Box::new(move |event| {
                let _ = tx.send(HarnessEvent::Gateway(event));
            }),
        );
        self.gateway = Some(gateway);
    }

    fn admit_and_submit(&mut self, cut: &MarketCut, slot: u32) -> Result<(), String> {
        let best_ask = cut
            .asks
            .first()
            .map(|level| level.price)
            .ok_or_else(|| "cut has no asks".to_string())?;
        let best_bid = cut.bids.first().map(|level| level.price);
        let reference = cut.last_price.or(best_bid).unwrap_or(best_ask);
        // Marketable IOC: buy 50 bps above the current best ask so the order still
        // crosses if it is written after one or two newer market cuts (a real service
        // can legitimately write a queued order after the next cut has been published).
        let limit = Price::from_raw(best_ask.raw() + best_ask.raw() / 200);
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: self.logical_run.clone(),
            scope: ScopeId::new("sim-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"gateway-e2e-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{}", cut.cut_ref.apply_sequence),
        };
        let decision_key = DecisionKey {
            strategy_id: self.strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let proposal = proposal_for(
            decision_key,
            trigger,
            cut.cut_ref.clone(),
            self.strategy.clone(),
            self.logical_run.clone(),
            self.core.auth_generation(),
            self.core.metrics().financial_revision,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side: Side::Buy,
                price: limit,
                qty: Qty::parse("1").unwrap(),
            }],
        );
        let logical = cut.cut_ref.logical_time.clone();
        let mono = self.clock.now();
        let receipt = self
            .core
            .admit(&proposal, &logical, &mono, Some(reference))
            .map_err(|e| format!("core admit: {e}"))?;
        if receipt.order_refs.is_empty() {
            return Err(format!("order not admitted: {:?}", receipt.disposition));
        }
        for order in receipt.order_refs {
            self.trails.push(Trail {
                client_order_id: order.client_order_id.as_str().to_string(),
                logical_order_id: Some(order.logical_order_id),
                ..Default::default()
            });
            let queued = self.clock.now().ticks_ns;
            let Some(gateway) = &self.gateway else {
                return Err("gateway not started".into());
            };
            if !gateway.submit(order, queued) {
                return Err("gateway queue backpressure".into());
            }
        }
        Ok(())
    }

    fn absorb_events(&mut self) {
        let events = self.core.drain_events();
        for event in &events {
            match event.event_type {
                DomainEventType::TransportInstalled => {
                    if let Some(order_id) = event.order_ref {
                        if let Some(trail) = self
                            .trails
                            .iter_mut()
                            .find(|trail| trail.logical_order_id == Some(order_id))
                        {
                            trail.transport_installed.push(event.clone());
                        }
                    }
                }
                DomainEventType::OrderTerminal => {
                    if let Some(order_id) = event.order_ref {
                        if let Some(trail) = self
                            .trails
                            .iter_mut()
                            .find(|trail| trail.logical_order_id == Some(order_id))
                        {
                            trail.terminal = Some(event.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        if journal_enabled() {
            if let Some(journal) = self.journal.as_mut() {
                let stream_id = self.journal_stream_id.clone();
                journal.append(&stream_id, &events);
            }
        }
        self.events.extend(events);
        for trail in self.trails.iter_mut() {
            let Some(order_id) = trail.logical_order_id else {
                continue;
            };
            if let Some(entry) = self.core.order(&order_id) {
                trail.state = entry.state.as_str().to_string();
                trail.writer_started = entry.writer_started;
                trail.handed_off = entry.handed_off;
                trail.attempt_id = entry.attempt_id;
            }
        }
    }

    fn handle_event(&mut self, event: HarnessEvent) {
        match event {
            HarnessEvent::Gateway(GatewayEvent::Fact(fact)) => {
                let mono = self.clock.now();
                let logical = LogicalTime::new(self.timeline.clone(), mono.ticks_ns);
                match self.core.install_transport_fact(&fact, &logical, &mono) {
                    Ok(()) => {
                        if let Some(trail) = self
                            .trails
                            .iter_mut()
                            .find(|trail| trail.logical_order_id == Some(fact.logical_order_id))
                        {
                            trail.facts.push(fact);
                        }
                    }
                    Err(err) => self.errors.push(format!(
                        "install_transport_fact({:?}, seq {}): {err}",
                        fact.kind, fact.writer_sequence
                    )),
                }
                self.absorb_events();
            }
            HarnessEvent::Gateway(GatewayEvent::RefusedCancelOpen(_)) => panic!("unexpected cancellation proof"),
            HarnessEvent::Gateway(GatewayEvent::TransportError(detail)) => {
                self.errors.push(format!("gateway transport error: {detail}"));
            }
            HarnessEvent::Venue(VenueAdapterEvent::Reports(reports)) => {
                for report in reports {
                    let mono = self.clock.now();
                    let logical = LogicalTime::new(self.timeline.clone(), mono.ticks_ns);
                    match self.core.apply_report(&report, &logical, &mono) {
                        Ok(()) => {
                            if let Some(trail) = self
                                .trails
                                .iter_mut()
                                .find(|trail| trail.client_order_id == report.client_order_id)
                            {
                                trail.reports.push(report);
                            }
                        }
                        Err(err) => self.errors.push(format!(
                            "apply_report({:?}, {}): {err}",
                            report.kind, report.client_order_id
                        )),
                    }
                }
                self.absorb_events();
            }
            HarnessEvent::Venue(VenueAdapterEvent::Link { .. }) => {}
            HarnessEvent::Venue(VenueAdapterEvent::Error { code, detail }) => {
                self.errors.push(format!("venue error {code}: {detail}"));
            }
            HarnessEvent::Cut(cut) => {
                if cut.cut_ref.apply_sequence <= self.last_cut_seq {
                    return;
                }
                if let Err(err) = cut.validate() {
                    self.errors.push(format!("invalid cut: {err}"));
                    return;
                }
                self.last_cut_seq = cut.cut_ref.apply_sequence;
                let published = {
                    let Some(adapter) = self.adapter.as_ref() else {
                        self.errors.push("cut before venue adapter ready".into());
                        return;
                    };
                    adapter.publish_market(
                        cut.cut_ref.apply_sequence,
                        &cut.bids,
                        &cut.asks,
                        cut.last_price,
                    )
                };
                if let Err(err) = published {
                    self.errors.push(format!("publish venue market: {err}"));
                    return;
                }
                match cut.cut_ref.apply_sequence {
                    2 => {
                        if let Err(err) = self.admit_and_submit(&cut, 0) {
                            self.errors.push(err);
                        }
                    }
                    6 => {
                        if let Err(err) = self.admit_and_submit(&cut, 1) {
                            self.errors.push(err);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn done(&self) -> bool {
        self.trails.len() == 2
            && self
                .trails
                .iter()
                .all(|trail| trail.terminal.is_some() && trail.facts.len() == 2)
            && self
                .journal
                .as_ref()
                .map(|journal| journal.failures.is_empty())
                .unwrap_or(true)
    }

    fn max_event_sequence(&self) -> u64 {
        self.events
            .iter()
            .map(|event| event.sequence)
            .max()
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// Real-binary process fixtures
// ---------------------------------------------------------------------------

fn write_boot_file(path: &Path, tag: &str) {
    std::fs::create_dir_all(path.parent().expect("boot dir")).expect("boot dir");
    std::fs::write(path, format!("boot-gateway-e2e-{tag}\n")).expect("boot file");
}

fn venue_config(run_dir: &Path, boot_file: &Path, timeline: &str) -> Json {
    Json::object()
        .set("bind", Json::str(VENUE_ADDR))
        .set("token", Json::str(VENUE_TOKEN))
        .set("boot_file", Json::str(boot_file.to_string_lossy().to_string()))
        .set("venue", Json::str("sim"))
        .set("account", Json::str("sim-custody-acct"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("base", Json::str("BTC"))
        .set("quote", Json::str("USDT"))
        .set("base_liquidity", Json::str("1000"))
        .set("quote_liquidity", Json::str("1000000"))
        .set("fee_bps", Json::int(10))
        .set(
            "tape_path",
            Json::str(run_dir.join("state/venue-tape.jsonl").to_string_lossy().to_string()),
        )
        .set(
            "ready_file",
            Json::str(run_dir.join("ready/venue.json").to_string_lossy().to_string()),
        )
        .set("timeline", Json::str(timeline.to_string()))
        // Controlled canary: reject the first order so the transport evidence covers
        // "exchange rejected after a real send".
        .set("reject_first_orders", Json::int(1))
}

fn reader_config(run_dir: &Path, boot_file: &Path, timeline: &str, dataset: &Path) -> Json {
    Json::object()
        .set("service_addr", Json::str(SERVICE_ADDR))
        .set("token", Json::str(IPC_TOKEN))
        .set("boot_file", Json::str(boot_file.to_string_lossy().to_string()))
        .set("dataset", Json::str(dataset.to_string_lossy().to_string()))
        .set("interval_ms", Json::int(5))
        .set("loop", Json::Bool(false))
        .set("limit", Json::int(20))
        .set(
            "raw_dir",
            Json::str(run_dir.join("raw").to_string_lossy().to_string()),
        )
        .set(
            "ready_file",
            Json::str(run_dir.join("ready/reader.json").to_string_lossy().to_string()),
        )
        .set("venue", Json::str("sim"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("timeline", Json::str(timeline.to_string()))
        .set("source_generation", Json::int(1))
        .set("start_sequence", Json::int(1))
}

fn journal_config(run_dir: &Path, boot_file: &Path) -> Json {
    let pg = Json::object()
        .set(
            "host",
            Json::str(std::env::var("MYRMEON_GATEWAY_PG_HOST").unwrap_or_else(|_| "127.0.0.1".into())),
        )
        .set(
            "port",
            Json::int(
                std::env::var("MYRMEON_GATEWAY_PG_PORT")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(55432),
            ),
        )
        .set(
            "user",
            Json::str(std::env::var("MYRMEON_GATEWAY_PG_USER").unwrap_or_else(|_| "myrmeon_c".into())),
        )
        .set(
            "password",
            Json::str(
                std::env::var("MYRMEON_GATEWAY_PG_PASSWORD").unwrap_or_else(|_| "myrmeon_c_test_pw".into()),
            ),
        )
        .set(
            "database",
            Json::str(
                std::env::var("MYRMEON_GATEWAY_PG_DATABASE").unwrap_or_else(|_| "myrmeon_c_test".into()),
            ),
        );
    Json::object()
        .set("bind", Json::str(JOURNAL_ADDR))
        .set("token", Json::str(JOURNAL_TOKEN))
        .set("boot_file", Json::str(boot_file.to_string_lossy().to_string()))
        .set(
            "state_dir",
            Json::str(run_dir.join("journal-state").to_string_lossy().to_string()),
        )
        .set(
            "ready_file",
            Json::str(run_dir.join("ready/journal.json").to_string_lossy().to_string()),
        )
        .set("pg", pg)
        .set("max_received", Json::int(200_000))
}

fn spawn_service_listener(tx: mpsc::Sender<HarnessEvent>, boot: String) {
    let listener: TcpListener = bind(SERVICE_ADDR).expect("bind harness service listener 51103");
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            if set_timeouts(&stream, 600_000, 60_000).is_err() {
                continue;
            }
            let Ok(hello) = handshake_server(&mut stream, IPC_TOKEN, &boot) else {
                continue;
            };
            if hello.str_field("role").unwrap_or("") != "READER" {
                let _ = write_frame(
                    &mut stream,
                    &protocol::error_message("EXPECTED_READER", "harness accepts the Reader lane"),
                );
                continue;
            }
            let welcome = protocol::message(protocol::WELCOME)
                .set("role", Json::str("SERVICE"))
                .set("pid", Json::int(std::process::id() as i64));
            if write_frame(&mut stream, &welcome).is_err() {
                continue;
            }
            loop {
                let Ok(message) = read_frame(&mut stream) else { break };
                if message.str_field("type") == Ok(protocol::MARKET_CUT) {
                    if let Some(cut_json) = message.get("cut") {
                        if let Ok(cut) = MarketCut::from_json(cut_json) {
                            if tx.send(HarnessEvent::Cut(cut)).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The end-to-end test
// ---------------------------------------------------------------------------

#[test]
fn gateway_transport_end_to_end_with_real_venue_and_reader() {
    if e2e_skipped() {
        eprintln!("SKIP gateway_e2e: MYRMEON_GATEWAY_E2E is disabled");
        return;
    }
    let Some(venue_bin) = find_bin("myrmeon-sim-venue") else {
        eprintln!(
            "SKIP gateway_e2e: myrmeon-sim-venue binary not found in {:?}; run `cargo build -p myrmeon-runtime --bins` first",
            bin_search_dirs()
        );
        return;
    };
    let Some(reader_bin) = find_bin("myrmeon-reader") else {
        eprintln!("SKIP gateway_e2e: myrmeon-reader binary not found");
        return;
    };
    let journal_bin = find_bin("myrmeon-journal");
    let use_journal = journal_enabled() && journal_bin.is_some();
    if journal_enabled() && journal_bin.is_none() {
        eprintln!(
            "note gateway_e2e: myrmeon-journal binary not found; continuing without the durable journal"
        );
    }

    let root = candidate_root();
    let tag = RunTag::new();
    let tag_text = tag.short().to_string();
    let run_dir = root
        .join("evidence")
        .join("gateway")
        .join("run")
        .join(format!("e2e-{tag_text}"));
    let evidence_dir = root.join("evidence").join("gateway").join("e2e-harness");
    std::fs::create_dir_all(&evidence_dir).expect("evidence dir");
    for sub in ["state", "ready", "logs", "raw", "journal-state"] {
        std::fs::create_dir_all(run_dir.join(sub)).expect("run subdir");
    }
    let boot_file = run_dir.join("state/boot-namespace.txt");
    write_boot_file(&boot_file, &tag_text);
    let boot = std::fs::read_to_string(&boot_file)
        .unwrap()
        .trim()
        .to_string();
    let timeline = format!("gateway-e2e-timeline-{tag_text}");

    // --- configurations (never the shared run/) -----------------------------
    let venue_cfg = run_dir.join("venue.json");
    let reader_cfg = run_dir.join("reader.json");
    let journal_cfg = run_dir.join("journal.json");
    jsonutil::save(&venue_cfg, &venue_config(&run_dir, &boot_file, &timeline)).expect("venue cfg");
    jsonutil::save(
        &reader_cfg,
        &reader_config(
            &run_dir,
            &boot_file,
            &timeline,
            &root.join("datasets").join("synthetic-spot-600.jsonl"),
        ),
    )
    .expect("reader cfg");
    jsonutil::save(&journal_cfg, &journal_config(&run_dir, &boot_file)).expect("journal cfg");

    let mut processes = ProcGuard::new();
    // The service-side listener must be up before the Reader starts.
    let (tx, rx) = mpsc::channel::<HarnessEvent>();
    spawn_service_listener(tx.clone(), boot.clone());

    let mut journal_process_started = false;
    if use_journal {
        if let Some(exe) = &journal_bin {
            match processes.spawn("journal", exe, &journal_cfg, &run_dir.join("logs")) {
                Ok(()) => journal_process_started = true,
                Err(err) => eprintln!("note gateway_e2e: journal spawn failed: {err}"),
            }
        }
    }
    processes
        .spawn("venue", &venue_bin, &venue_cfg, &run_dir.join("logs"))
        .expect("spawn venue");
    wait_ready(
        &mut processes,
        "venue",
        &run_dir,
        &run_dir.join("ready/venue.json"),
        Duration::from_secs(20),
    )
    .expect("venue ready");
    let mut journal_ready = false;
    if journal_process_started {
        match wait_ready(
            &mut processes,
            "journal",
            &run_dir,
            &run_dir.join("ready/journal.json"),
            Duration::from_secs(15),
        ) {
            Ok(()) => journal_ready = true,
            Err(err) => eprintln!("note gateway_e2e: {err}"),
        }
    }

    // --- harness state: adapter + gateway writer + core ---------------------
    let mut e2e = E2e::new(&tag_text);
    if journal_ready {
        match JournalLink::connect(&boot) {
            Ok(link) => e2e.journal = Some(link),
            Err(err) => e2e.errors.push(err),
        }
    }
    {
        let sink_tx = tx.clone();
        e2e.adapter = Some(
            VenueAdapter::connect(
                &VenueAdapterConfig::new(
                    VENUE_ADDR,
                    VENUE_TOKEN,
                    boot.clone(),
                    "gateway-e2e-harness",
                ),
                Box::new(move |event| sink_tx.send(HarnessEvent::Venue(event)).is_ok()),
            )
            .expect("venue adapter connect"),
        );
    }
    e2e.start(
        tx.clone(),
        run_dir.join("state/gateway-facts.jsonl"),
        run_dir.join("state/gateway-latency.jsonl"),
    );

    // Start the real Reader last: it connects to the 51103 listener.
    processes
        .spawn("reader", &reader_bin, &reader_cfg, &run_dir.join("logs"))
        .expect("spawn reader");

    // --- main harness loop: one Core turn per event --------------------------
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(event) => e2e.handle_event(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if e2e.done() {
            break;
        }
    }
    e2e.absorb_events();
    if !e2e.done() {
        e2e.errors
            .push("end-to-end timeout before both orders reached a terminal state".into());
    }

    // --- query / cancel stubs over the live framed venue connection ---------
    let stub_clients: Vec<String> = e2e
        .trails
        .iter()
        .map(|trail| trail.client_order_id.clone())
        .collect();
    let mut stub_report = Vec::new();
    let mut stub_errors = Vec::new();
    for client_id in stub_clients {
        let Some(adapter) = e2e.adapter.as_ref() else {
            break;
        };
        let query = adapter.query_order(&client_id);
        let cancel = adapter.cancel_order(&client_id);
        let mut record = Json::object().set("client_order_id", Json::str(client_id.clone()));
        match &query {
            Ok(result) => {
                record = record.set(
                    "query",
                    Json::object()
                        .set("known", Json::Bool(result.known))
                        .set(
                            "venue_order_id",
                            match &result.venue_order_id {
                                Some(id) => Json::str(id.clone()),
                                None => Json::Null,
                            },
                        )
                        .set("filled_qty", Json::str(result.filled_qty.clone()))
                        .set("trade_count", Json::int(result.trade_count as i64)),
                );
            }
            Err(err) => {
                record = record.set(
                    "query",
                    Json::object().set("error", Json::str(err.to_string())),
                );
                stub_errors.push(format!("query stub {client_id}: {err}"));
            }
        }
        match &cancel {
            Ok(result) => {
                record = record.set(
                    "cancel",
                    Json::object()
                        .set("accepted", Json::Bool(result.accepted))
                        .set("reason", Json::str(result.reason.clone())),
                );
            }
            Err(err) => {
                record = record.set(
                    "cancel",
                    Json::object().set("error", Json::str(err.to_string())),
                );
                stub_errors.push(format!("cancel stub {client_id}: {err}"));
            }
        }
        stub_report.push(record);
    }
    e2e.errors.extend(stub_errors);

    // --- teardown ------------------------------------------------------------
    if let Some(mut gateway) = e2e.gateway.take() {
        gateway.shutdown();
    }
    e2e.adapter = None;
    std::thread::sleep(Duration::from_millis(80));
    processes.kill_all();

    // --- evidence ------------------------------------------------------------
    let count_facts = |trail: &Trail, kind: TransportKind| {
        trail.facts.iter().filter(|fact| fact.kind == kind).count()
    };
    let total_writer_started: usize = e2e
        .trails
        .iter()
        .map(|trail| count_facts(trail, TransportKind::WriterStarted))
        .sum();
    let total_handed_off: usize = e2e
        .trails
        .iter()
        .map(|trail| count_facts(trail, TransportKind::HandedOff))
        .sum();
    let total_transport_installed: usize = e2e
        .trails
        .iter()
        .map(|trail| trail.transport_installed.len())
        .sum();

    let orders_json = Json::array(
        e2e.trails
            .iter()
            .map(|trail| {
                Json::object()
                    .set("client_order_id", Json::str(trail.client_order_id.clone()))
                    .set(
                        "logical_order_id",
                        trail
                            .logical_order_id
                            .map(|id| Json::str(id.hex()))
                            .unwrap_or(Json::Null),
                    )
                    .set(
                        "attempt_id",
                        trail
                            .attempt_id
                            .map(|id| Json::str(id.hex()))
                            .unwrap_or(Json::Null),
                    )
                    .set("state", Json::str(trail.state.clone()))
                    .set("writer_started", Json::Bool(trail.writer_started))
                    .set("handed_off", Json::Bool(trail.handed_off))
                    .set(
                        "writer_facts",
                        Json::array(trail.facts.iter().map(TransportFact::to_json).collect()),
                    )
                    .set(
                        "venue_reports",
                        Json::array(trail.reports.iter().map(VenueReport::to_json).collect()),
                    )
                    .set(
                        "transport_installed_events",
                        Json::array(
                            trail
                                .transport_installed
                                .iter()
                                .map(DomainEvent::to_json)
                                .collect(),
                        ),
                    )
                    .set(
                        "terminal_event",
                        trail
                            .terminal
                            .as_ref()
                            .map(DomainEvent::to_json)
                            .unwrap_or(Json::Null),
                    )
            })
            .collect(),
    );

    let journal_json = match e2e.journal.as_ref() {
        Some(journal) => Json::object()
            .set("stream_id", Json::str(journal.stream_id.clone()))
            .set("epoch", Json::int(journal.epoch as i64))
            .set("acks", Json::int(journal.acks.len() as i64))
            .set("durable_prefix", Json::int(journal.durable_prefix() as i64))
            .set(
                "last_ack",
                journal
                    .last_ack()
                    .map(JournalAck::to_json)
                    .unwrap_or(Json::Null),
            )
            .set(
                "failures",
                Json::array(journal.failures.iter().cloned().map(Json::str).collect()),
            ),
        None => Json::Null,
    };

    let rejected_order = e2e.trails.iter().find(|trail| {
        trail
            .reports
            .iter()
            .any(|report| report.kind == VenueReportKind::Rejected)
    });
    let rejected_has_send_facts = rejected_order
        .map(|trail| {
            trail.facts.len() == 2
                && trail.transport_installed.len() == 2
                && trail.writer_started
                && trail.handed_off
                && trail.state == "REJECTED"
                && trail.terminal.is_some()
        })
        .unwrap_or(false);
    let filled_order = e2e.trails.iter().find(|trail| {
        trail
            .reports
            .iter()
            .any(|report| report.kind == VenueReportKind::Filled)
    });
    let filled_has_send_facts = filled_order
        .map(|trail| {
            trail.facts.len() == 2
                && trail.transport_installed.len() == 2
                && trail.terminal.is_some()
        })
        .unwrap_or(false);

    let mut failures: Vec<String> = Vec::new();
    failures.extend(e2e.errors.iter().cloned());
    if e2e.trails.len() != 2 {
        failures.push(format!(
            "expected 2 admitted orders, got {}",
            e2e.trails.len()
        ));
    }
    if total_writer_started != 2 {
        failures.push(format!(
            "expected 2 WRITER_STARTED facts for 2 actual sends, got {total_writer_started}"
        ));
    }
    if total_handed_off != 2 {
        failures.push(format!(
            "expected 2 HANDED_OFF facts for 2 actual sends, got {total_handed_off}"
        ));
    }
    if total_transport_installed != 4 {
        failures.push(format!(
            "expected 4 TRANSPORT_INSTALLED domain events (2 per actual send), got {total_transport_installed}"
        ));
    }
    if !rejected_has_send_facts {
        failures.push(
            "REJECTED order did not keep its send facts / TRANSPORT_INSTALLED events".into(),
        );
    }
    if !filled_has_send_facts {
        failures.push("FILLED order is missing transport facts".into());
    }
    let journal_prefix = e2e
        .journal
        .as_ref()
        .map(JournalLink::durable_prefix)
        .unwrap_or(0);
    if use_journal && journal_ready && journal_prefix < e2e.max_event_sequence() {
        failures.push(format!(
            "journal durable prefix {journal_prefix} < last economic sequence {}",
            e2e.max_event_sequence()
        ));
    }

    let report = Json::object()
        .set(
            "schema",
            Json::str("myrmeon-gateway-transport-e2e/1"),
        )
        .set(
            "verdict",
            Json::str(if failures.is_empty() { "PASS" } else { "FAIL" }),
        )
        .set("tag", Json::str(tag_text.clone()))
        .set("run_dir", Json::str(run_dir.to_string_lossy().to_string()))
        .set(
            "ports",
            Json::object()
                .set("venue", Json::str(VENUE_ADDR))
                .set("journal", Json::str(JOURNAL_ADDR))
                .set("service", Json::str(SERVICE_ADDR)),
        )
        .set(
            "binaries",
            Json::object()
                .set("venue", Json::str(venue_bin.to_string_lossy().to_string()))
                .set("reader", Json::str(reader_bin.to_string_lossy().to_string()))
                .set(
                    "journal",
                    match &journal_bin {
                        Some(path) => Json::str(path.to_string_lossy().to_string()),
                        None => Json::Null,
                    },
                ),
        )
        .set("boot_namespace", Json::str(boot.clone()))
        .set("journal_stream_id", Json::str(e2e.journal_stream_id.clone()))
        .set("journal", journal_json)
        .set(
            "summary",
            Json::object()
                .set("orders", Json::int(e2e.trails.len() as i64))
                .set("actual_sends", Json::int(total_handed_off as i64))
                .set("writer_started_facts", Json::int(total_writer_started as i64))
                .set("handed_off_facts", Json::int(total_handed_off as i64))
                .set(
                    "transport_installed_events",
                    Json::int(total_transport_installed as i64),
                )
                .set("economic_events", Json::int(e2e.events.len() as i64))
                .set(
                    "max_event_sequence",
                    Json::int(e2e.max_event_sequence() as i64),
                )
                .set(
                    "rejected_order_kept_send_facts",
                    Json::Bool(rejected_has_send_facts),
                )
                .set(
                    "filled_order_has_send_facts",
                    Json::Bool(filled_has_send_facts),
                ),
        )
        .set("orders", orders_json)
        .set("stubs", Json::array(stub_report))
        .set(
            "failures",
            Json::array(failures.iter().cloned().map(Json::str).collect()),
        );
    let report_path = evidence_dir.join("report.json");
    jsonutil::save(&report_path, &report).expect("write evidence report");
    let mut event_lines = String::new();
    for event in &e2e.events {
        event_lines.push_str(&event.to_json().canonical_string());
        event_lines.push('\n');
    }
    std::fs::write(evidence_dir.join("domain-events.jsonl"), event_lines)
        .expect("write domain events");
    let mut fact_lines = String::new();
    for trail in &e2e.trails {
        for fact in &trail.facts {
            fact_lines.push_str(&fact.to_json().canonical_string());
            fact_lines.push('\n');
        }
    }
    std::fs::write(evidence_dir.join("transport-facts.jsonl"), fact_lines)
        .expect("write transport facts");

    eprintln!(
        "gateway_e2e verdict={} report={} orders={} transports={} rejected_kept={}",
        if failures.is_empty() { "PASS" } else { "FAIL" },
        report_path.display(),
        e2e.trails.len(),
        total_transport_installed,
        rejected_has_send_facts
    );
    if !failures.is_empty() {
        panic!("gateway end-to-end evidence failed:\n{}", failures.join("\n"));
    }
}
