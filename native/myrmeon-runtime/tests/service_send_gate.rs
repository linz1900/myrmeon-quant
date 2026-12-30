//! R03/R04 evidence: the service-side send gate.
//!
//! * management commands are scope/tag + mode bound (a STOP for another scope closes
//!   nothing);
//! * the in-memory lane gate closes first and stays closed even when the durable revoke
//!   fails (the named failure path);
//! * every authorization-generation bump is published to the Gateway, and an order approved
//!   under the old generation is fenced at the final write boundary - it never reaches the
//!   wire (`PROVEN_NOT_SENT` / `auth-generation`), which is the proof that an old
//!   application send task cannot send after STOP/recovery;
//! * orders queued after STOP are proven locally-not-sent (`stop-closed`), never sent.
//!
//! These are service-integration tests for task-7 (service.rs + gateway.rs surface); the
//! wire transport is a recording mock so "no bytes" is directly observable.

use myrmeon_core::core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, ControlAction, ControlCommand, DecisionProposal, Disposition,
    TransportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId, Mode,
    Product, ScopeId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};
use myrmeon_runtime::gateway::{GatewayEvent, GatewayWriter, GatewayWriterConfig, VenueTransport};
use myrmeon_runtime::service::{
    control_scope_allowed, publish_auth_generation_bump, revoke_stop_durably, StopRevokeOutcome,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct RecordingVenue {
    writes: Arc<Mutex<Vec<Json>>>,
}

impl RecordingVenue {
    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }
}

impl VenueTransport for RecordingVenue {
    fn send_order(
        &self,
        message: &Json,
        first: &mut myrmeon_runtime::gateway::FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || Ok(4))?;
        self.writes.lock().unwrap().push(message.clone());
        Ok(())
    }

    fn endpoint(&self) -> String {
        "mock://venue".into()
    }
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("crate dir")
                .join("target")
        })
}

fn temp_dir(name: &str) -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = target_dir()
        .join("service-integration-tests")
        .join(format!("{}-{}-{}", std::process::id(), name, nanos));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

struct Harness {
    core: EconomicCore,
    clock: AuthorityClockHandle,
    logical: LogicalTime,
    timeline: TimelineId,
    strategy: StrategyId,
    venue: RecordingVenue,
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    gateway: Option<GatewayWriter>,
    dir: PathBuf,
    next_slot: u32,
}

impl Harness {
    fn new(name: &str) -> Harness {
        let timeline = TimelineId::new("tl-service-gate-test").unwrap();
        let descriptor = descriptor_for(
            "dom-service-gate",
            "risk-service-gate",
            Mode::Paper,
            "sim",
            "svc-gate-acct",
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
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: Cash::parse("20000").unwrap(),
                max_open_orders: 16,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(Cash::parse("10000").unwrap()),
            client_namespace: "svc.gate.test".into(),
            logical_run: LogicalRunId::new("svc-gate-run").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(&AssetId::new("USDT").unwrap(), Cash::parse("10000").unwrap())
            .unwrap();
        let strategy = StrategyId::new("svc-gate-strategy").unwrap();
        core.allocate(
            &strategy,
            &AssetId::new("USDT").unwrap(),
            Cash::parse("6000").unwrap(),
        )
        .unwrap();
        let clock = AuthorityClockHandle::new("boot-service-gate-test");
        let dir = temp_dir(name);
        Harness {
            core,
            logical: LogicalTime::new(timeline.clone(), 1_000),
            timeline,
            strategy,
            venue: RecordingVenue::default(),
            sink: Arc::new(Mutex::new(Vec::new())),
            clock,
            gateway: None,
            dir,
            next_slot: 0,
        }
    }

    fn start(&mut self, stopped: bool) {
        let mut config = GatewayWriterConfig::new(
            "gw-service-gate-test",
            Mode::Paper,
            "svc-gate-acct",
            "mock://venue",
        );
        config.rate_capacity = 100;
        config.rate_refill_per_second = 100;
        config.initial_auth_generation = self.core.auth_generation();
        config.initial_stopped = stopped;
        let sink = self.sink.clone();
        let transport: Arc<dyn VenueTransport> = Arc::new(self.venue.clone());
        let gateway = GatewayWriter::spawn(
            config,
            transport,
            self.clock.clone(),
            Box::new(move |event| {
                sink.lock().unwrap().push(event);
            }),
        );
        self.gateway = Some(gateway);
    }

    fn gateway(&self) -> &GatewayWriter {
        self.gateway.as_ref().expect("gateway started")
    }

    fn admit(&mut self, side: Side, price: &str, qty: &str) -> ApprovedOrderRef {
        let slot = self.next_slot;
        self.next_slot += 1;
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("svc-gate-run").unwrap(),
            scope: ScopeId::new("sim-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"svc-gate-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: self.strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref("sim-BTCUSDT", slot as u64 + 1, &self.timeline).unwrap();
        let proposal: DecisionProposal = proposal_for(
            decision_key,
            trigger,
            cut,
            self.strategy.clone(),
            LogicalRunId::new("svc-gate-run").unwrap(),
            self.core.auth_generation(),
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        );
        let receipt = self
            .core
            .admit(
                &proposal,
                &self.logical,
                &self.clock.now(),
                Some(Price::parse(price).unwrap()),
            )
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        receipt.order_refs[0].clone()
    }

    fn wait_for_facts(&self, expected: usize) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let count = self
                .sink
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, GatewayEvent::Fact(_)))
                .count();
            if count >= expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("gateway produced fewer than {expected} facts");
    }

    fn facts(&self) -> Vec<myrmeon_core::event::TransportFact> {
        self.sink
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                GatewayEvent::Fact(fact) => Some(fact.clone()),
                _ => None,
            })
            .collect()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(mut gateway) = self.gateway.take() {
            gateway.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stop_command(
    command_scope: ScopeId,
    action_scope: ScopeId,
    mode: Mode,
) -> ControlCommand {
    ControlCommand::new(
        "control-client",
        "stop-command-1",
        mode,
        command_scope,
        0,
        None,
        ControlAction::Stop {
            scope: action_scope,
            reason: "operator stop".into(),
        },
    )
    .unwrap()
}

#[test]
fn management_command_is_scope_and_mode_bound() {
    let lane = ScopeId::new("sim-BTCUSDT").unwrap();
    let other = ScopeId::new("binance-spot-ETHUSDT").unwrap();
    assert_eq!(
        control_scope_allowed(
            &lane,
            Mode::Paper,
            &stop_command(lane.clone(), lane.clone(), Mode::Paper)
        ),
        Ok(())
    );
    // A STOP for another lane must be refused before it can close this lane's gate.
    assert_eq!(
        control_scope_allowed(
            &lane,
            Mode::Paper,
            &stop_command(other.clone(), other.clone(), Mode::Paper)
        ),
        Err("CONTROL_SCOPE_MISMATCH")
    );
    // A command whose envelope scope matches but whose action names another scope is a
    // mismatched payload, not authority over this lane.
    assert_eq!(
        control_scope_allowed(
            &lane,
            Mode::Paper,
            &stop_command(lane.clone(), other, Mode::Paper)
        ),
        Err("CONTROL_SCOPE_MISMATCH")
    );
    // Mode is part of the lane identity: PAPER commands never touch a BACKTEST lane.
    assert_eq!(
        control_scope_allowed(
            &lane,
            Mode::Paper,
            &stop_command(lane.clone(), lane.clone(), Mode::Backtest)
        ),
        Err("CONTROL_MODE_MISMATCH")
    );
}

#[test]
fn auth_generation_bump_is_published_and_fences_old_approved_orders() {
    let mut h = Harness::new("auth-publish");
    h.start(false);
    // An order approved under generation 1 is queued but not yet dequeued by the writer.
    let old_order = h.admit(Side::Buy, "100", "1");
    assert_eq!(old_order.auth_generation, 1);
    // The recovery path publishes the generation bump to Core and Gateway together.
    let new_generation = publish_auth_generation_bump(
        &mut h.core,
        h.gateway.as_ref().expect("gateway started"),
    );
    assert_eq!(new_generation, 2);
    assert_eq!(h.core.auth_generation(), 2, "the Core must adopt the bump");
    assert_eq!(
        h.gateway().auth_generation(),
        2,
        "every Core bump must be published to the Gateway before it may write"
    );
    // The old application task's already-approved order reaches the final write boundary
    // and is fenced: no wire bytes, PROVEN_NOT_SENT with the auth-generation digest.
    assert!(h.gateway().submit(old_order.clone(), h.clock.now().ticks_ns));
    h.wait_for_facts(1);
    assert_eq!(h.venue.write_count(), 0, "old generation order must not reach the wire");
    let facts = h.facts();
    assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(facts[0].wire_digest, Digest::of(b"auth-generation"));
    assert_eq!(h.gateway().sent_count(), 0);
    // The fenced order is not claimable again afterwards: a second submit also sends nothing.
    assert!(h.gateway().submit(old_order, h.clock.now().ticks_ns));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.venue.write_count(), 0);
    assert_eq!(h.gateway().claimed_count(), 1);
    // A freshly approved order (generation 2) is the only one that may be written.
    let fresh_order = h.admit(Side::Buy, "100", "1");
    assert_eq!(fresh_order.auth_generation, 2);
    assert!(h.gateway().submit(fresh_order, h.clock.now().ticks_ns));
    h.wait_for_facts(3);
    assert_eq!(h.venue.write_count(), 1, "only the new-generation order is sent");
    assert_eq!(h.gateway().sent_count(), 1);
}

#[test]
fn stop_closes_the_wire_gate_first_and_keeps_it_closed_after_a_failed_durable_revoke() {
    let mut h = Harness::new("stop-failure-gate");
    h.start(false);
    let _first = h.admit(Side::Buy, "100", "1");
    // R04 in-memory-first STOP: the lane gate closes even though the durable revoke below
    // is deliberately made to fail (a directory sits at the stop-file path).
    h.gateway().stop();
    assert!(h.gateway().is_stopped());
    let blocking_stop_path = h.dir.join("blocked-stop.json");
    std::fs::create_dir_all(&blocking_stop_path).unwrap();
    let outcome = revoke_stop_durably(
        &blocking_stop_path,
        &Json::object().set("type", Json::str("STOP")),
    );
    match outcome {
        StopRevokeOutcome::Durable { .. } => panic!("durable revoke must fail on a directory"),
        StopRevokeOutcome::MemoryOnly { failure } => {
            assert!(failure.starts_with("DURABLE_REVOKE_FAILED: "), "got {failure:?}");
        }
    }
    // Even with the durable failure, the in-memory gate is still closed and a queued
    // approved order is proven locally-not-sent, never written.
    assert!(h.gateway().is_stopped());
    let queued = h.admit(Side::Buy, "100", "1");
    assert!(h.gateway().submit(queued, h.clock.now().ticks_ns));
    h.wait_for_facts(1);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.venue.write_count(), 0, "STOP must not send anything");
    let facts = h.facts();
    assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(facts[0].wire_digest, Digest::of(b"stop-closed"));
    assert_eq!(h.gateway().sent_count(), 0);
    assert_eq!(h.gateway().is_stopped(), true);
}
