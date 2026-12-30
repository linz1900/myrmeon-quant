//! Background reads for late, nonresident order identities in an eligible Paper lane.
use super::*;
use myrmeon_core::core::HistoricalOrderReader;
use myrmeon_core::ids::LogicalOrderId;
use myrmeon_core::oms::OrderEntry;
use std::sync::atomic::AtomicBool;

#[derive(Default)]
pub(super) struct QueueSignals {
    armed: AtomicBool,
    pub(super) venue_report_full: AtomicBool,
}

#[derive(Clone)]
pub(super) struct FinancialSender {
    fast: UrgentIngress,
    bounded: Option<mpsc::SyncSender<Event>>,
    signals: Arc<QueueSignals>,
}

impl FinancialSender {
    pub(super) fn queue_signals(&self) -> Option<Arc<QueueSignals>> {
        self.bounded.as_ref().map(|_| self.signals.clone())
    }

    pub(super) fn send(&self, event: Event) -> bool {
        let Some(sender) = &self.bounded else { return self.fast.send(event); };
        // Batch acceptance precedes enqueue. Record only a real Full on a
        // venue report, then hand the same event to the blocking FIFO once.
        let event = if matches!(&event, Event::VenueReport(_, _)) {
            match sender.try_send(event) {
                Ok(()) => return self.wake(),
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
                Err(mpsc::TrySendError::Full(event)) => {
                    self.signals.venue_report_full.store(true, Ordering::Release);
                    #[cfg(test)]
                    paper_recovery_cuts::pressure::observed_full();
                    event
                }
            }
        } else {
            event
        };
        if sender.send(event).is_err() { return false; }
        self.wake()
    }

    fn wake(&self) -> bool {
        if !self.signals.armed.swap(true, Ordering::AcqRel) {
            let _ = self.fast.normal.send(Event::FinancialReady);
        }
        true
    }
}

#[derive(Clone)]
enum Key {
    Client(String),
    Order(LogicalOrderId),
}

pub(super) type LookupResult = Result<(String, OrderEntry)>;
pub(super) struct Lane {
    pub(super) sender: FinancialSender,
    rx: mpsc::Receiver<Event>,
    requests: Option<mpsc::SyncSender<Key>>,
    pending: Option<(Key, Event)>,
    recovered: Option<Event>,
    previous_writer: bool,
    dispatching: bool,
    disputed: bool,
    retry_at: Option<Instant>,
}

impl Lane {
    pub(super) fn new(fast: UrgentIngress, reader: Option<Arc<crate::economic_checkpoint::ArchiveReader>>, held: Option<&Json>) -> Result<Self> {
        // Backpressure reaches only the financial producer. The control/Journal
        // receiver stays available while one cold identity is being verified.
        let (bounded, rx) = mpsc::sync_channel(64);
        let (send, recv) = mpsc::sync_channel(1);
        let enabled = reader.is_some();
        if let Some(reader) = reader {
            let control = fast.clone();
            thread::Builder::new().name("historical-order-reader".into()).spawn(move || {
                while let Ok(key) = recv.recv() {
                    let result = match key {
                        Key::Client(client) => reader.by_client(&client),
                        Key::Order(order) => reader.by_id(order),
                    };
                    if !control.send(Event::HistoricalOrderLoaded(result)) { break; }
                }
            }).map_err(|error| EconError::InvalidInput(format!("historical order reader: {error}")))?;
        }
        let recovered = held.map(|raw| -> Result<Event> {
            let body = raw.get("body").ok_or(EconError::NotFound { what: "held financial input" })?;
            let mono = MonoTime::new(raw.str_field("received_boot")?, raw.int_field("received_ticks")?);
            match raw.str_field("kind")? {
                "VENUE_REPORT" => Ok(Event::VenueReport(VenueReport::from_json(body)?, mono)),
                "TRANSPORT" => Ok(Event::GatewayFact(TransportFact::from_json(body)?)),
                _ => Err(EconError::Conflict { what: "unknown held financial input" }),
            }
        }).transpose()?;
        Ok(Self { recovered, previous_writer: false, dispatching: false, disputed: false, sender: FinancialSender { fast, bounded: enabled.then_some(bounded), signals: Default::default() },
            rx, requests: enabled.then_some(send), pending: None, retry_at: None })
    }

    pub(super) fn drained_wake(&self) { self.sender.signals.armed.store(false, Ordering::Release); }

    // The held source from an earlier boot has to apply before a boundary,
    // but its counters and writer sequence belong to that previous boot.
    pub(super) fn replaying_previous_writer(&self) -> bool {
        self.previous_writer && self.dispatching
    }

    pub(super) fn next(&mut self, runtime: &mut Runtime) -> Option<Event> {
        #[cfg(test)]
        if paper_recovery_cuts::pressure::held() { return None; }
        let requests = self.requests.as_ref()?;
        if let Some((key, _)) = &self.pending {
            if self.retry_at.is_some_and(|when| Instant::now() >= when) && requests.try_send(key.clone()).is_ok() {
                self.retry_at = None;
            }
            return None;
        }
        if self.disputed { return None; }
        let recovering = self.recovered.is_some();
        self.previous_writer = recovering;
        let event = match self.recovered.take() {
            // The immutable held fact carries the original observation's clock. Redelivery
            // runs on this boot's clock, which is the basis of Runtime::visible_time.
            Some(Event::VenueReport(report, _)) => Event::VenueReport(report, runtime.authority.now()),
            Some(event) => event,
            None => self.rx.try_recv().ok()?,
        };
        let core = runtime.core();
        let key = match &event {
            Event::VenueReport(report, _) if report.account == core.config().descriptor.account
                && report.venue == core.config().descriptor.venue && core.instrument_base(&report.instrument).is_some()
                && core.historical_client_read_needed(&report.client_order_id) => Key::Client(report.client_order_id.clone()),
            Event::GatewayFact(fact) if core.historical_transport_read_needed(fact) => Key::Order(fact.logical_order_id),
            _ => { self.dispatching = recovering; return Some(event); }
        };
        if !recovering {
            let (kind, body, mono, logical) = match &event {
                Event::VenueReport(report, mono) => ("VENUE_REPORT", report.to_json(), mono.clone(), runtime.visible_time(mono, Some(&report.time))),
                Event::GatewayFact(fact) => {
                    let mono = runtime.authority.now();
                    ("TRANSPORT", fact.to_json(), mono.clone(), runtime.visible_time(&mono, None))
                }
                _ => unreachable!("only financial inputs start historical lookups"),
            };
            let raw = Json::object().set("kind", Json::str(kind)).set("body", body)
                .set("received_boot", Json::str(&mono.boot_namespace)).set("received_ticks", Json::int(mono.ticks_ns));
            if let Err(err) = runtime.core_mut().hold_historical_input(raw, &logical, &mono) {
                self.pending = Some((key, event));
                runtime.historical_read_pending = true;
                self.disputed = true;
                write_fault(runtime, runtime.faults.observe("RECOVERY", "HISTORICAL_ORDER_HOLD", "BLOCKED", faults::reason(&err)));
                return None;
            }
            flush_core_events(runtime);
        };
        self.retry_at = requests.try_send(key.clone()).err().map(|_| Instant::now() + Duration::from_secs(1));
        runtime.historical_read_pending = true;
        self.pending = Some((key, event));
        None
    }

    pub(super) fn financial_result(&mut self, runtime: &mut Runtime, applied: bool, logical: &LogicalTime, mono: &MonoTime) {
        if !self.dispatching { return; }
        self.dispatching = false;
        self.previous_writer = false;
        if applied && runtime.core_mut().complete_historical_input(logical, mono).is_ok() {
            runtime.historical_read_pending = false;
        } else {
            // Preserve the conflicting source input and the risk fence for recovery.
            self.disputed = true;
        }
    }

    pub(super) fn completed(&mut self, runtime: &mut Runtime, result: LookupResult) -> Option<Event> {
        let (key, event) = self.pending.as_ref()?;
        let installed = result.and_then(|(decision, order)| {
            let matches = match key { Key::Client(client) => order.client_order_id.as_str() == client, Key::Order(id) => order.id == *id };
            if !matches { return Err(EconError::Conflict { what: "historical order lookup returned a foreign identity" }); }
            let mono = match event { Event::VenueReport(_, time) => time.clone(), _ => runtime.authority.now() };
            let logical = match event {
                Event::VenueReport(report, _) => runtime.visible_time(&mono, Some(&report.time)),
                _ => runtime.visible_time(&mono, None),
            };
            runtime.core_mut().rehydrate_local_unsent(&decision, order, &logical, &mono)
        });
        match installed {
            Ok(()) => {
                self.retry_at = None;
                self.dispatching = true;
                self.pending.take().map(|(_, event)| event)
            }
            Err(error) => {
                self.retry_at = Some(Instant::now() + Duration::from_secs(1));
                write_fault(runtime, runtime.faults.observe("RECOVERY", "HISTORICAL_ORDER_LOOKUP",
                    "BLOCKED", faults::reason(&error)).set("evidence", match event {
                        Event::VenueReport(report, _) => report.to_json(),
                        Event::GatewayFact(fact) => fact.to_json(),
                        _ => Json::Null,
                    }));
                None
            }
        }
    }
}

pub(super) fn retire_batch(runtime: &mut Runtime) {
    if !runtime.economic_restore_complete || runtime.backpressure || runtime.historical_read_pending
        || !runtime.groups.is_empty() || journal_admission_blocked(runtime) { return; }
    let Some((policy, batch)) = runtime.economic_publisher.as_ref().and_then(|p| p.take_retirement_batch()) else { return; };
    let started = Instant::now();
    let mut used = 0usize;
    let mono = runtime.authority.now();
    let logical = runtime.visible_time(&mono, None);
    let mut changed = false;
    for proof in batch {
        if started.elapsed().as_nanos() >= policy.time_ns as u128 { break; }
        let Ok(bytes) = proof.uint_field::<usize>("retirement_bytes") else { break; };
        used = used.saturating_add(bytes);
        if used > policy.bytes { break; }
        match runtime.core_mut().archive_local_unsent(&proof, &logical, &mono) {
            Ok(removed) => changed |= removed,
            Err(err) => {
                write_fault(runtime, runtime.faults.observe("RECOVERY", "ORDER_ARCHIVAL", "BLOCKED", faults::reason(&err)));
                break;
            }
        }
    }
    if changed { flush_core_events(runtime); }
}

