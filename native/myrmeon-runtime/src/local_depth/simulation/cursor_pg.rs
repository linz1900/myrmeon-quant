//! A long-lived private Journal owns one epoch. Its clients die before
//! receiving commit confirmation. The parent owns the independent simulator.
use super::committed::{reconstruct, Audit, Evidence, Placement};
use super::*;
use crate::{
    journal::{self, prefix::replay::Pin},
    jsonutil,
    local_depth::placement::commitment,
    protocol,
    recovery::{load_durable_epochs, replay_durable_epochs, DurableEpoch, RecoveryConfig},
};
use myrmeon_core::event::{DomainEventType, VenueReportKind};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
    pg::PgConnection,
};
use std::{
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

mod feed;

const TOKEN: &str = "cash-test-private-journal";
const CHILD: &str = "MYRMEON_CASH_PG_JOURNAL";
const CHILD_TEST: &str = "cash_committed_journal_child";
const LANE: &str = "cash-pg";
const STREAM: &str = "domain:cash";
const INPUT: &str = "MYRMEON_CASH_EXPERIMENT_SHA256";
const BINDING: &str = "MYRMEON_CASH_TEST_BINDING";
const STAGE: &str = "MYRMEON_CASH_TEST_STAGE";
const ORIGINAL: &str = "MYRMEON_CASH_TEST_EVENTS";
const PLACEMENT: &str = "MYRMEON_CASH_TEST_PLACEMENT";

include!("../../service/rv5_paused_fills/guarded_journal.rs");
include!("../../service/rv5_paused_fills/journal_wire.rs");

fn config(lane: &Path, pg: Json) -> Json {
    journal_config(lane, pg).set("rolling_prefix", Json::Bool(true))
}

#[test]
#[ignore = "only the disposable cash parent starts this Journal"]
fn cash_committed_journal_child() {
    let (lane, pg) = disposable_lane();
    assert_eq!(std::env::var(CHILD).unwrap(), "1");
    run_journal_child(&lane.join("journal.json"), &config(&lane, pg));
}

fn pinned(key: &str) -> Digest {
    Digest::parse_hex(&std::env::var(key).unwrap()).unwrap()
}

fn encoded(events: &[DomainEvent]) -> Json {
    Json::array(events.iter().map(DomainEvent::to_json).collect())
}

fn save(lane: &Path, name: &str, doc: &Json) {
    let path = lane.join(name);
    assert!(!path.exists());
    jsonutil::save_durable(&path, doc).unwrap();
}

// Once captured, the cut is passed unchanged to the next client. The
// external observer retains the same tuple outside the Rust process tree.
#[derive(Clone, Copy)]
struct Retained {
    journal: Digest,
    placement: Option<Digest>,
    binding: Digest,
}

struct Case {
    lane: PathBuf,
    cfg: RecoveryConfig,
    request: Json,
    pin: Digest,
    mode: Mode,
    kind: &'static str,
    order_step: usize,
}

impl Case {
    fn partial(&self) -> bool {
        matches!(self.kind, "partial" | "stream")
    }

    fn epochs(&self) -> Vec<DurableEpoch> {
        let mut db = PgConnection::connect(&self.cfg.pg).unwrap();
        load_durable_epochs(&mut db, STREAM, None, 64).unwrap()
    }

    fn captures(&self) -> Vec<Placement> {
        if std::env::var_os(PLACEMENT).is_none() {
            return vec![];
        }
        let file = jsonutil::load(&self.lane.join("placement")).unwrap();
        let rows = |key| {
            array(&file, key)
                .unwrap()
                .iter()
                .map(|row| {
                    let value = VenueReport::from_json(row).unwrap();
                    assert_eq!(&value.to_json(), row);
                    value
                })
                .collect()
        };
        vec![Placement {
            commitment: pinned(PLACEMENT),
            order: ApprovedOrderRef::from_json(field(&file, "order").unwrap()).unwrap(),
            reports: rows("reports"),
            observed: rows("observed"),
        }]
    }

    fn inspect(&self, through: usize) -> Audit {
        let epochs = self.epochs();
        let captures = self.captures();
        let proof = Evidence {
            request: self.pin,
            through,
            journal: pinned(ORIGINAL),
            placements: &captures,
            binding: pinned(BINDING),
        };
        reconstruct(&self.request, &epochs, &proof).unwrap()
    }

    fn settled(&self, through: usize) -> Json {
        let Audit::Settled(report) = self.inspect(through) else {
            panic!("pending response cannot advance")
        };
        assert_eq!(report.int_field("submissions").unwrap(), 0);
        assert_eq!(report.int_field("processed").unwrap(), through as i64);
        report
    }

    fn proposal(&self, through: usize) -> Json {
        let prior = (self.kind == "stream" && through > 1).then(|| self.prior_case(through - 1));
        let original = prior.as_ref().unwrap_or(self);
        let previous = (through > 1).then(|| original.settled(through - 1));
        Contract::read(&original.request, original.pin)
            .unwrap()
            .open(|mut run, mut source| {
                assert_eq!(run.actors.len(), 1);
                let clock = VirtualClock::new(run.core.timeline().clone(), 0);
                if let Some(prior) = previous {
                    run = run.restore(&prior, &mut source, &clock, through - 1)?;
                }
                let start = run.journal.len();
                let (row, cut) = if self.kind == "stream" {
                    feed::Feed::new(&self.request)?.advance(&mut run, &clock, &self.request)?
                } else {
                    run.advance(&mut source, &clock)?
                };
                let receipt = run.decide(0, &row, &cut, &clock)?;
                assert_eq!(run.actors[0].state.samples, through as u64);
                let order = if through == self.order_step {
                    let [approved] = receipt.order_refs.as_slice() else {
                        panic!("expected one admission")
                    };
                    run.transport(approved, &row.logical_time)?;
                    approved.to_json()
                } else {
                    assert!(receipt.order_refs.is_empty());
                    if self.kind != "signal" && through == 1 {
                        assert_eq!(run.actors[0].state.accepted_cursor, 0);
                        assert_eq!(run.core.financial_revision(), 0);
                        assert_eq!(run.journal[0].payload.str_field("code")?, "RISK_LIMIT");
                    } else {
                        assert_eq!(receipt.disposition, Disposition::Accepted);
                    }
                    run.balanced()?;
                    Json::Null
                };
                Ok(Json::object()
                    .set("events", encoded(&run.journal[start..]))
                    .set("order", order))
            })
            .unwrap()
    }

    // Invoked only after the Journal listener, the synthetic peer and all
    // original Rust owners have exited. No previous client report is read.
    fn reopen(&self) {
        let epochs = self.epochs();
        let receipts = self.captures();
        let proof = Evidence {
            request: self.pin,
            through: 3,
            journal: pinned(ORIGINAL),
            placements: &receipts,
            binding: pinned(BINDING),
        };
        assert_eq!(receipts.len(), 1);
        assert!(reconstruct(
            &self.request,
            &epochs,
            &Evidence {
                placements: &[],
                ..proof
            }
        )
        .is_err());
        assert!(reconstruct(
            &self.request,
            &epochs,
            &Evidence {
                through: 2,
                ..proof
            }
        )
        .is_err());
        let mut altered = receipts.clone();
        altered[0].observed[0].fee = Cash::ZERO;
        assert!(reconstruct(
            &self.request,
            &epochs,
            &Evidence {
                placements: &altered,
                ..proof
            }
        )
        .is_err());
        let Audit::Settled(report) = reconstruct(&self.request, &epochs, &proof).unwrap() else {
            panic!("unsettled")
        };
        assert_eq!(self.epochs(), epochs);
        assert_eq!(report.int_field("submissions").unwrap(), 0);
        eprintln!(
            "CASH_REOPENED pid={} projection={} refused=3 submissions=0",
            std::process::id(),
            Digest::of_json(&report).hex()
        );
    }

    fn child(&self, name: &str, step: usize) {
        let read_only = name.starts_with("read") || name == "repeat";
        let doc = if read_only {
            let report = self.settled(step);
            let worker = field(field(&report, "workers").unwrap(), "a").unwrap();
            assert_eq!(worker.int_field("samples").unwrap(), step as i64);
            let cursor = if self.kind != "signal" {
                [0, 2, 4]
            } else {
                [2, 8, 9]
            };
            assert_eq!(
                worker.int_field("accepted_cursor").unwrap(),
                cursor[step - 1]
            );
            Json::object().set("projection", Json::str(Digest::of_json(&report).hex()))
        } else if matches!(name, "ack" | "partial" | "settle") {
            let Audit::ReceiptTail {
                after,
                last_event,
                events,
            } = self.inspect(step)
            else {
                panic!("missing economic tail")
            };
            let events = if name == "ack" {
                assert_eq!(events.len(), 3);
                assert_eq!(events[0].event_type, DomainEventType::OrderAcknowledged);
                &events[..1]
            } else if name == "settle" && self.partial() {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].event_type, DomainEventType::OrderTerminal);
                &events[..]
            } else {
                assert_eq!(events.len(), 2);
                assert_eq!(events[0].event_type, DomainEventType::FillApplied);
                assert_eq!(events[1].event_type, DomainEventType::OrderTerminal);
                if name == "partial" {
                    &events[..1]
                } else {
                    &events[..]
                }
            };
            Json::object()
                .set("events", encoded(events))
                .set("after", Json::int(after as i64))
                .set("last_event", Json::str(last_event.hex()))
        } else {
            self.proposal(step)
        };
        save(&self.lane, name, &doc);
        if !read_only {
            // No confirmation can arrive on this pipe. EOF bounds the child
            // lifetime even if the test parent itself terminates.
            use std::io::Read;
            let _ = std::io::stdin().read(&mut [0]);
            panic!("expected interruption before the owner's ACK");
        }
    }

    fn start(&self, name: &str, step: usize, retained: Option<Retained>) -> (Journal, Json) {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        let case = format!(
            "cash_{}_pg_{}",
            self.kind,
            self.mode.as_str().to_ascii_lowercase()
        );
        cmd.args(["--ignored", "--nocapture", "--test-threads=1", &case])
            .env(STAGE, format!("{name}-{step}"))
            .env_remove(ORIGINAL)
            .env_remove(PLACEMENT)
            .env_remove(BINDING)
            .stdin(Stdio::piped());
        if self.kind == "stream" {
            feed::restrict_client(&mut cmd, step);
        }
        if let Some(witness) = retained {
            cmd.env(ORIGINAL, witness.journal.hex())
                .env(BINDING, witness.binding.hex());
            if let Some(pin) = witness.placement {
                cmd.env(PLACEMENT, pin.hex());
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut process = Journal(cmd.spawn().unwrap());
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(result) = jsonutil::load(&self.lane.join(name)) {
                return (process, result);
            }
            assert!(
                process.0.try_wait().unwrap().is_none() && Instant::now() < until,
                "failed child {name}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn audit(
        &self,
        name: &str,
        step: usize,
        events: &[DomainEvent],
        retained: Option<Retained>,
    ) -> Digest {
        let (mut reader, doc) = self.start(name, step, retained);
        let pid = reader.0.id();
        assert!(reader.0.wait().unwrap().success());
        assert_eq!(self.epochs()[0].events, events);
        eprintln!(
            "CASH_AUDIT stage={name} pid={pid} through={step} end={}",
            events.len()
        );
        Digest::parse_hex(doc.str_field("projection").unwrap()).unwrap()
    }
}

fn epoch(events: &[DomainEvent]) -> DurableEpoch {
    DurableEpoch {
        epoch: 1,
        durable_prefix: events.len() as u64,
        durable_digest: events.last().unwrap().event_id,
        events: events.to_vec(),
    }
}

fn take_order(
    run: &mut Run<'_>,
    order: &ApprovedOrderRef,
    at: LogicalTime,
    admission: &EconomicCore,
    lane: &Path,
    partial: bool,
) -> Digest {
    assert_eq!(
        admission
            .accepted_receipts()
            .flat_map(|r| &r.order_refs)
            .collect::<Vec<_>>(),
        vec![order]
    );
    let entry = admission.order(&order.logical_order_id).unwrap();
    assert!(entry.handed_off && entry.fills.is_empty() && admission.order_obligation_open(entry));
    assert_eq!(order.venue, run.terms.id().venue);
    assert_eq!(order.instrument, run.terms.id().listing);
    assert!(run.venue.seen_client_orders.is_empty());
    let reports = run
        .venue
        .submit_ioc(
            &order.client_order_id,
            order.side,
            order.price,
            order.qty,
            at,
        )
        .unwrap();
    assert_eq!(reports.len(), if partial { 3 } else { 2 });
    let fill_kind = if partial {
        VenueReportKind::PartiallyFilled
    } else {
        VenueReportKind::Filled
    };
    assert_eq!(reports[1].kind, fill_kind);
    let pin = commitment(admission, run.terms, order, &reports).unwrap();
    let [fill] = run.venue.trades.as_slice() else {
        panic!("expected one trade")
    };
    assert_eq!(fill.client_order_id, order.client_order_id.as_str());
    assert_eq!(fill.side, order.side);
    let observed = VenueReport {
        venue_order_id: fill.venue_order_id.clone(),
        native_trade_id: Some(fill.native_trade_id.clone()),
        client_order_id: fill.client_order_id.clone(),
        instrument: fill.instrument.clone().unwrap(),
        qty: fill.qty,
        price: fill.price,
        fee: fill.fee,
        fee_asset: fill.fee_asset.clone().unwrap(),
        gross_quote: fill.gross_quote,
        time: LogicalTime::new(admission.timeline().clone(), fill.at_ns),
        claim_position: fill.claim_position.clone(),
        venue: run.terms.id().venue.clone(),
        account: admission.config().descriptor.account.clone(),
        kind: fill_kind,
        provenance: "sim-venue".into(),
    };
    assert_eq!(observed, reports[1]);
    let mut history = vec![observed.to_json()];
    if partial {
        assert_eq!(reports[2].kind, VenueReportKind::Canceled);
        assert_eq!(reports[2].qty, fill.qty);
        history.push(reports[2].to_json());
    }
    save(
        lane,
        "placement",
        &Json::object()
            .set("order", order.to_json())
            .set(
                "reports",
                Json::array(reports.iter().map(VenueReport::to_json).collect()),
            )
            .set("observed", Json::array(history)),
    );
    pin
}

impl Case {
    fn parent(&self, mut run: Run<'_>, mut source: LocalDepth) -> Result<()> {
        // Independent fixture expectations for a 0.5-unit IOC at 102.
        // The same interrupted writer is exercised on both fee schedules.
        let (full_hold, partial_qty, partial_fee, remainder, cash_after) =
            match (self.kind, run.terms.fee_bps().0) {
                ("stream", 37) => ("51.1887", "0.25", "0.09435", "25.59435", "374.40565"),
                (_, 10) => ("51.051", "0.2", "0.0204", "30.6306", "379.5796"),
                _ => panic!("unexpected local cash test fee"),
            };
        let (journal, mut socket) = connect_with_opening(&self.lane, Some((&run.core, false)));
        let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
            .set("stream_id", Json::str(STREAM))
            .set("last_epoch", Json::int(0))
            .set("durable_prefix", Json::int(0))
            .set("durable_digest", Json::str(Digest::ZERO.hex()));
        write_frame(&mut socket, &genesis).unwrap();
        let head_pin = Pin::from_journal(STREAM, &read_frame(&mut socket).unwrap())?;
        assert_eq!(head_pin.admitted_sequence(), 0);
        let mut events: Vec<DomainEvent> = vec![];
        let mut placement = None;
        let mut retained = None;
        let mut last = None;
        let mut placed = 0;
        let clock = VirtualClock::new(run.core.timeline().clone(), 0);
        let mut checkpoint = run.core.clone();
        let mut feed = if self.kind == "stream" {
            assert_eq!(run.total, 1);
            Some(feed::Feed::new(&self.request)?)
        } else {
            assert_eq!(run.total, 3);
            None
        };
        for step in 1..=3 {
            let (pin, row) = if let Some(input) = &mut feed {
                let (pin, request) = input.receive(&self.lane, step);
                let (row, _) = input.advance(&mut run, &clock, &request)?;
                (pin, row)
            } else {
                (self.pin, run.advance(&mut source, &clock)?.0)
            };
            let ordinary = format!("row{step}");
            let steps = if step == self.order_step && self.partial() {
                vec!["handoff", "ack", "partial", "settle"]
            } else if step == self.order_step {
                vec!["handoff", "ack", "settle"]
            } else {
                vec![ordinary.as_str()]
            };
            for stage in steps {
                let (mut owner, doc) = self.start(stage, step, retained);
                let prior = events.len() as u64;
                let current = Pin::from_journal(STREAM, &head(&mut socket, STREAM))?;
                assert_eq!(current.anchor.position.sequence, prior);
                if let Some(original) = events.last() {
                    assert_eq!(current.anchor.position.event_id, original.event_id);
                }
                if matches!(stage, "ack" | "partial" | "settle") {
                    assert_eq!(doc.uint_field::<u64>("after")?, prior);
                    assert_eq!(
                        doc.str_field("last_event")?,
                        current.anchor.position.event_id.hex()
                    );
                }
                let new = array(&doc, "events")?
                    .iter()
                    .map(DomainEvent::from_json)
                    .collect::<Result<Vec<_>>>()?;
                if stage == "settle" && self.partial() {
                    assert_eq!(new.len(), 1);
                    assert_eq!(new[0].event_type, DomainEventType::OrderTerminal);
                    assert_eq!(new[0].payload.str_field("released")?, remainder);
                }
                assert_eq!(
                    new.len(),
                    match stage {
                        "handoff" => 4,
                        "settle" if !self.partial() => 2,
                        _ => 1,
                    }
                );
                events.extend(new);
                let batch = epoch(&events);
                commit(&mut socket, STREAM, &batch, prior);
                let saved = self.epochs();
                assert_eq!(saved, std::slice::from_ref(&batch));
                let mut direct = run.core.clone();
                replay_durable_epochs(&saved, &mut direct)?;
                let mut suffix =
                    EconomicCore::from_recovery_image(checkpoint.compact_recovery_image()?)?;
                replay_durable_epochs(&saved, &mut suffix)?;
                assert_eq!(direct.recovery_image()?, suffix.recovery_image()?);
                checkpoint = direct;
                if stage == "handoff" {
                    let order = ApprovedOrderRef::from_json(field(&doc, "order")?)?;
                    assert!(placement.is_none());
                    placed += 1;
                    placement = Some(take_order(
                        &mut run,
                        &order,
                        row.logical_time.clone(),
                        &checkpoint,
                        &self.lane,
                        self.partial(),
                    ));
                }
                let original = Digest::of_json(&encoded(&events));
                let binding = committed::bind(pin, step, original, placement.as_slice())?;
                retained = Some(Retained {
                    journal: original,
                    placement,
                    binding,
                });
                let peer = placement.map_or_else(|| "none".into(), |pin| pin.hex());
                eprintln!(
                    "CASH_WITNESS through={step} end={} journal={} placement={peer} binding={}",
                    events.len(),
                    original.hex(),
                    binding.hex()
                );
                let pid = owner.0.id();
                assert!(owner.0.try_wait().unwrap().is_none());
                owner.0.kill().unwrap();
                assert!(!owner.0.wait().unwrap().success());
                eprintln!(
                    "CASH_CUT stage={stage} pid={pid} through={step} end={}",
                    events.len()
                );
                if matches!(stage, "handoff" | "ack" | "partial") {
                    let entry = checkpoint.orders().next().unwrap().1;
                    assert!(checkpoint.order_obligation_open(entry));
                    let strategy = checkpoint.ledger().strategy(&entry.strategy).unwrap();
                    let held = strategy.assets.balance(run.terms.assets().1).reserved;
                    assert_eq!(
                        held.to_canonical(),
                        if stage == "partial" {
                            assert_eq!(strategy.fees_paid.to_canonical(), partial_fee);
                            assert_eq!(
                                strategy
                                    .assets
                                    .balance(run.terms.assets().0)
                                    .free
                                    .to_canonical(),
                                partial_qty
                            );
                            remainder
                        } else if self.kind != "signal" {
                            full_hold
                        } else {
                            "80.08"
                        }
                    );
                }
            }
            last = Some(self.audit(&format!("read{step}"), step, &events, retained));
        }
        drop(socket);
        drop(journal);
        let repeated = self.audit("repeat", 3, &events, retained);
        assert_eq!(Some(repeated), last);
        assert_eq!(events.len(), 9);
        assert_eq!(placed, 1);
        assert_eq!(run.venue.seen_client_orders.len(), 1);
        assert_eq!(run.venue.trades.len(), 1);
        let final_state = checkpoint
            .ledger()
            .strategy(&run.actors[0].manifest.strategy_id)
            .unwrap();
        let (base, quote) = run.terms.assets();
        assert_eq!(final_state.assets.balance(quote).reserved, Cash::ZERO);
        let amounts = if self.partial() {
            (partial_qty, cash_after, partial_fee)
        } else if self.kind == "cursor" {
            ("0.5", "348.949", "0.051")
        } else {
            ("0.8", "319.92", "0.08")
        };
        assert_eq!(
            final_state.assets.balance(base).free.to_canonical(),
            amounts.0
        );
        assert_eq!(
            final_state.assets.balance(quote).free.to_canonical(),
            amounts.1
        );
        assert_eq!(final_state.fees_paid.to_canonical(), amounts.2);
        eprintln!("LIVE_PG CASH kind={} mode={} epoch=1 durable=9 placements={placed} trades=1 recovery_submissions=0 projection={}",self.kind,self.mode.as_str(),repeated.hex());
        Ok(())
    }
}

fn run(mode: Mode, kind: &'static str) {
    let (lane, pg) = disposable_lane();
    let doc = config(&lane, pg);
    let cfg = RecoveryConfig::from_json(
        &doc.clone()
            .set("stream_id", Json::str(STREAM))
            .set("timeline", Json::str("local")),
    )
    .unwrap();
    let (pin, request) = if kind == "stream" {
        let step = match std::env::var(STAGE) {
            Ok(stage) if stage == "reopen" => 3,
            Ok(stage) => stage.split_once('-').unwrap().1.parse().unwrap(),
            Err(_) => 1,
        };
        feed::visible(&lane, step)
    } else {
        let request = jsonutil::load(&lane.parent().unwrap().join("experiment.json")).unwrap();
        let pin = pinned(INPUT);
        assert_eq!(Digest::of_json(&request), pin);
        (pin, request)
    };
    let is_signal = kind == "signal";
    let case = Case {
        lane,
        cfg,
        request,
        pin,
        mode,
        kind,
        order_step: if is_signal { 1 } else { 3 },
    };
    let contract = Contract::read(&case.request, pin).unwrap();
    assert_eq!(contract.mode, mode);
    assert_eq!(contract.signal.is_some(), is_signal);
    assert_eq!(
        contract.target.str_field("schema").unwrap(),
        "local-cash-run/3"
    );
    if let Ok(stage) = std::env::var(STAGE) {
        if stage == "reopen" {
            return case.reopen();
        }
        let (name, step) = stage.split_once('-').unwrap();
        return case.child(name, step.parse().unwrap());
    }
    std::fs::create_dir(&case.lane).unwrap();
    save(&case.lane, "journal.json", &doc);
    contract
        .open(|run, source| case.parent(run, source))
        .unwrap();
}

#[test]
#[ignore = "guarded disposable PG only"]
fn cash_cursor_pg_paper() {
    run(Mode::Paper, "cursor")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn cash_cursor_pg_backtest() {
    run(Mode::Backtest, "cursor")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn cash_signal_pg_paper() {
    run(Mode::Paper, "signal")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn cash_signal_pg_backtest() {
    run(Mode::Backtest, "signal")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn cash_partial_pg_paper() {
    run(Mode::Paper, "partial")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn cash_partial_pg_backtest() {
    run(Mode::Backtest, "partial")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn cash_stream_pg_paper() {
    run(Mode::Paper, "stream")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn cash_stream_pg_backtest() {
    run(Mode::Backtest, "stream")
}
