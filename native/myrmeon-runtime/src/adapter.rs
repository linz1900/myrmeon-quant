//! Controlled native venue adapter over the existing framed loopback protocol.
//!
//! This is the Service's client side of the independent simulated venue process
//! (`venue.rs`): authenticated handshake, real `VENUE_MARKET` publication, real
//! `VENUE_ORDER` handoff through a [`VenueTransport`], a demultiplexing report reader,
//! and explicit query/cancel stubs. No private API, no TLS stack, no new dependencies:
//! the wire format is the same length-prefixed canonical-JSON framing used by every
//! other candidate process (`myrmeon_platform::ipc`).
//!
//! # Service integration (replaces `connect_venue` and the raw venue report reader)
//!
//! ```ignore
//! let (venue, venue_events) = adapter::VenueAdapter::connect(
//!     &adapter::VenueAdapterConfig {
//!         addr: config.venue_addr.clone(),
//!         token: config.venue_token.clone(),
//!         boot_namespace: boot.clone(),
//!         logical_session: "trading-service".into(),
//!         read_timeout_ms: 60_000,
//!         write_timeout_ms: 60_000,
//!     },
//!     Box::new({
//!         let tx = tx.clone();
//!         move |event: adapter::VenueAdapterEvent| match event {
//!             adapter::VenueAdapterEvent::Reports(reports) => {
//!                 for report in reports {
//!                     let _ = tx.send(Event::VenueReport(report));
//!                 }
//!             }
//!             adapter::VenueAdapterEvent::Error { code, detail } => {
//!                 let _ = tx.send(Event::GatewayError(format!("venue {code}: {detail}")));
//!             }
//!         }
//!     }),
//! )?;
//! // The gateway writer uses this shared, mutex-serialised write transport:
//! let venue_transport = venue.transport();
//! // MARKET_CUT handling replaces the raw `write_frame(venue_market)` block:
//! venue.publish_market(cut.cut_ref.apply_sequence, &cut.bids, &cut.asks, cut.last_price)?;
//! ```
//!
//! ## Query / cancel stubs
//!
//! `query_order` and `cancel_order` are genuine framed request/response calls against
//! the controlled venue but deliberately minimal: the venue can answer "known order /
//! filled qty / venue order id" and refuses cancels for IOC orders that are terminal at
//! submission (`CANCEL_NOT_SUPPORTED`). They exist so reconciliation code has a typed
//! seam; the candidate never uses them to mutate economic state.
//!
//! ## Writer capability and STOP scoping (V2.1 §16)
//!
//! The shared write transport reports a *writer capability*: the authenticated venue
//! endpoint plus this adapter's logical session (`VenueAdapter::capability`). The Gateway
//! writer adopts it at spawn and a management STOP must name it, so a STOP addressed to a
//! superseded venue connection can never close the live writer
//! (`gateway::GatewayWriter::writer_capability`, `StopTarget`, `WriterAuthority`).
//!
//! The report reader thread reads from an independent `TcpStream` clone and never takes
//! the write mutex, so a slow/blocked order write cannot delay `VENUE_REPORTS` delivery
//! to the Service: `UNKNOWN`/fill reports keep flowing while a send is in progress.
//! Order framing and control frames still share one mutex-serialised write stream so they
//! can never interleave inside a frame.

use crate::gateway::VenueTransport;
use crate::protocol;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{Level, VenueReport};
use myrmeon_core::fixed::Price;
use myrmeon_core::json::Json;
use myrmeon_platform::ipc::{handshake_client, read_frame_from, set_timeouts, PeerRole, MAX_FRAME_BYTES};
use std::collections::BTreeMap;
use std::net::{TcpStream, Shutdown};
use std::io::{self, Read};
use std::time::Instant;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

/// Query/cancel stub message types. `protocol.rs` is frozen for this candidate, so the
/// adapter owns the two controlled-extension frame names; the venue accepts them on the
/// same authenticated connection.
pub const VENUE_QUERY: &str = "VENUE_QUERY";
pub const VENUE_QUERY_RESULT: &str = "VENUE_QUERY_RESULT";
pub const VENUE_CANCEL: &str = "VENUE_CANCEL";
pub const VENUE_CANCEL_RESULT: &str = "VENUE_CANCEL_RESULT";

/// Default request/response timeout for the query/cancel stubs.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Connection parameters for the controlled venue adapter.
#[derive(Debug, Clone)]
pub struct VenueAdapterConfig {
    pub addr: String,
    pub token: String,
    pub boot_namespace: String,
    pub logical_session: String,
    pub read_timeout_ms: u64,
    pub write_timeout_ms: u64,
}

impl VenueAdapterConfig {
    pub fn new(
        addr: impl Into<String>,
        token: impl Into<String>,
        boot_namespace: impl Into<String>,
        logical_session: impl Into<String>,
    ) -> VenueAdapterConfig {
        VenueAdapterConfig {
            addr: addr.into(),
            token: token.into(),
            boot_namespace: boot_namespace.into(),
            logical_session: logical_session.into(),
            read_timeout_ms: 60_000,
            write_timeout_ms: 60_000,
        }
    }
}

/// Venue facts pushed by the adapter reader thread into the Service loop.
#[derive(Debug, Clone)]
pub enum VenueAdapterEvent {
    /// Parsed execution reports, in venue order.
    Reports(Vec<VenueReport>),
    /// Report stream continuity is lost or has been proven again on the same peer.
    Link { connected: bool },
    /// Protocol-level venue error (malformed frame, unknown order, unsupported op).
    Error { code: String, detail: String },
}

/// Result of the controlled order-status query stub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenueQueryResult {
    pub client_order_id: String,
    pub known: bool,
    pub venue_order_id: Option<String>,
    pub filled_qty: String,
    pub trade_count: u64,
}

/// Result of the controlled cancel stub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenueCancelResult {
    pub client_order_id: String,
    pub accepted: bool,
    pub reason: String,
}

enum PendingReply {
    Query(mpsc::SyncSender<Json>),
    Cancel(mpsc::SyncSender<Json>),
}

/// One registered nonblocking socket, shared by the report reader and writers.
#[derive(Debug)]
struct Connection {
    io: tokio::net::TcpStream,
    driver: tokio::runtime::Runtime,
    interrupt: TcpStream,
    write_lock: Mutex<()>,
    write_timeout: Duration,
    retired: AtomicBool,
}

impl Connection {
    fn open(config: &VenueAdapterConfig) -> io::Result<(Arc<Self>, Json)> {
        let mut socket = TcpStream::connect(&config.addr)?;
        set_timeouts(&socket, config.read_timeout_ms, config.write_timeout_ms).map_err(io::Error::other)?;
        let welcome = handshake_client(&mut socket, PeerRole::Worker, &config.token,
            &config.boot_namespace, &config.logical_session).map_err(|err| match err {
                myrmeon_platform::ipc::IpcError::Unauthorized(_) => io::Error::new(io::ErrorKind::PermissionDenied, "venue rejected the session"),
                other => io::Error::other(other),
            })?;
        if welcome.str_field("type").ok() != Some("WELCOME") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "venue rejected handshake"));
        }
        socket.set_nonblocking(true)?;
        let interrupt = socket.try_clone()?;
        let driver = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_io().enable_time().build()?;
        let io = { let _enter = driver.enter(); tokio::net::TcpStream::from_std(socket)? };
        Ok((Arc::new(Self { io, driver, interrupt, write_lock: Mutex::new(()),
            write_timeout: Duration::from_millis(config.write_timeout_ms), retired: AtomicBool::new(false) }), welcome))
    }

    fn wait_write(&self, deadline: Instant) -> io::Result<()> {
        self.driver.block_on(async {
            tokio::time::timeout_at(deadline.into(), self.io.writable()).await?
        })
    }

    // Ok(false) means this call observed a previously retired socket *before* writing.
    fn frame(&self, body: &[u8], gate: &mut crate::gateway::FirstWrite<'_>) -> io::Result<bool> {
        let header = (body.len() as u32).to_be_bytes();
        let _serial = self.write_lock.lock().map_err(|_| io::Error::other("venue write lock"))?;
        if self.retired.load(Ordering::Acquire) { return Ok(false); }
        let deadline = Instant::now() + self.write_timeout;
        let prefix = loop {
            self.wait_write(deadline)?;
            match gate(&mut || self.io.try_write(&header)) {
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => continue,
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                result => break result?,
            }
        };
        // No complete order can reach the peer until the header-prefix fact was emitted.
        // An error after any prefix poisons the framing of this connection.
        let result = (|| {
            for mut bytes in [&header[prefix..], body] {
                while !bytes.is_empty() {
                    self.wait_write(deadline)?;
                    match gate(&mut || self.io.try_write(bytes)) {
                        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(n) => bytes = &bytes[n..],
                        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => continue,
                        Err(e) => return Err(e),
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = &result {
            if error.kind() == io::ErrorKind::PermissionDenied {
                // A partial frame cannot be followed by another request. Send FIN and
                // let the reader drain any reports for earlier, completed orders.
                self.retired.store(true, Ordering::Release);
                let _ = self.interrupt.shutdown(Shutdown::Write);
            } else {
                let _ = self.interrupt.shutdown(Shutdown::Both);
            }
        }
        result.map(|()| true)
    }
}

pub(crate) const VENUE_MARKET_CAPACITY: usize = 512;
pub(crate) const VENUE_MARKET_BYTES: u64 = MAX_FRAME_BYTES as u64 + 4;

/// Refusing a cut can hide a liquidity change. Only a new source generation or a
/// verified same-generation baseline may reopen this instrument's publication.
#[derive(Debug, Default)]
pub(crate) struct MarketPublicationGaps {
    instruments: BTreeMap<String, u64>,
    sealed: bool,
}

impl MarketPublicationGaps {
    pub(crate) fn allows(&self, instrument: &str, generation: u64, baseline: bool) -> bool {
        !self.sealed && self.instruments.get(instrument).is_none_or(|dropped| {
            generation > *dropped || generation == *dropped && baseline
        })
    }

    pub(crate) fn refused(&mut self, instrument: &str, generation: u64) {
        if let Some(dropped) = self.instruments.get_mut(instrument) {
            *dropped = (*dropped).max(generation);
        } else if self.instruments.len() < VENUE_MARKET_CAPACITY {
            self.instruments.insert(instrument.to_owned(), generation);
        } else {
            self.sealed = true;
        }
    }

    pub(crate) fn accepted(&mut self, instrument: &str) {
        self.instruments.remove(instrument);
    }

    pub(crate) fn status_json(&self) -> Json {
        Json::object()
            .set("awaiting_baseline_instruments", Json::int(self.instruments.len() as i64))
            .set("sealed", Json::Bool(self.sealed))
    }
}

#[derive(Debug, Default)]
struct PendingMarkets {
    applied: i64,
    issued: i64,
    frames: std::collections::VecDeque<PendingMarket>,
    wire_bytes: u64,
    frames_peak: usize,
    wire_bytes_peak: u64,
    max_ack_age_ns: u64,
    capacity_rejections: u64,
    baseline_rejections: u64,
    gaps: MarketPublicationGaps,
}

#[derive(Debug)]
struct PendingMarket {
    body: Arc<[u8]>,
    queued_at: Instant,
}

impl PendingMarket {
    fn wire_bytes(&self) -> u64 {
        self.body.len() as u64 + 4
    }
}

impl PendingMarkets {
    fn issue(&mut self, seq: i64, body: Arc<[u8]>, instrument: &str, generation: u64, baseline: bool) -> io::Result<()> {
        if !self.gaps.allows(instrument, generation, baseline) {
            self.baseline_rejections += 1;
            return Err(io::Error::other("VENUE_MARKET_PREFIX_BASELINE_REQUIRED"));
        }
        let frame = PendingMarket { body, queued_at: Instant::now() };
        let wire_bytes = self.wire_bytes + frame.wire_bytes();
        if self.frames.len() >= VENUE_MARKET_CAPACITY || wire_bytes > VENUE_MARKET_BYTES {
            self.capacity_rejections += 1;
            self.gaps.refused(instrument, generation);
            return Err(io::Error::other("VENUE_MARKET_PREFIX_CAPACITY"));
        }
        self.gaps.accepted(instrument);
        self.wire_bytes = wire_bytes;
        self.issued = seq;
        self.frames.push_back(frame);
        self.frames_peak = self.frames_peak.max(self.frames.len());
        self.wire_bytes_peak = self.wire_bytes_peak.max(self.wire_bytes);
        Ok(())
    }

    fn acknowledge(&mut self, seq: i64) -> io::Result<()> {
        if !(self.applied..=self.issued).contains(&seq) { return Err(io::Error::other("invalid simulated market prefix")); }
        let count = (seq - self.applied) as usize;
        if count != 0 {
            let oldest = self.frames.front().expect("unacknowledged prefix").queued_at;
            self.max_ack_age_ns = self.max_ack_age_ns.max(
                oldest.elapsed().as_nanos().min(i64::MAX as u128) as u64,
            );
            for frame in self.frames.drain(..count) {
                self.wire_bytes -= frame.wire_bytes();
            }
        }
        self.applied = seq;
        Ok(())
    }

    fn status_json(&self) -> Json {
        let oldest_ns = self.frames.front().map_or(0, |frame|
            frame.queued_at.elapsed().as_nanos().min(i64::MAX as u128) as i64);
        Json::object()
            .set("issued", Json::int(self.issued))
            .set("applied", Json::int(self.applied))
            .set("pending_frames", Json::int(self.frames.len() as i64))
            .set("pending_wire_bytes", Json::int(self.wire_bytes as i64))
            .set("pending_frames_peak", Json::int(self.frames_peak as i64))
            .set("pending_wire_bytes_peak", Json::int(self.wire_bytes_peak as i64))
            .set("oldest_pending_ns", Json::int(oldest_ns))
            .set("max_ack_age_ns", Json::int(self.max_ack_age_ns as i64))
            .set("frame_capacity", Json::int(VENUE_MARKET_CAPACITY as i64))
            .set("wire_byte_capacity", Json::int(VENUE_MARKET_BYTES as i64))
            .set("capacity_rejections", Json::int(self.capacity_rejections as i64))
            .set("baseline_rejections", Json::int(self.baseline_rejections as i64))
            .set("gaps", self.gaps.status_json())
    }
}

#[cfg(test)]
#[test]
fn bounded_market_prefix_keeps_issued_sequence_and_requires_recovery_baseline() {
    let mut pending = PendingMarkets::default();
    let tiny = Arc::<[u8]>::from([42]);
    for seq in 1..=VENUE_MARKET_CAPACITY as i64 {
        pending.issue(seq, tiny.clone(), "BTCUSDT", 4, false).unwrap();
    }
    let last = VENUE_MARKET_CAPACITY as i64;
    assert_eq!(pending.issue(last + 1, tiny.clone(), "BTCUSDT", 4, false).unwrap_err().to_string(),
        "VENUE_MARKET_PREFIX_CAPACITY");
    assert_eq!(pending.issued, last);
    assert_eq!(pending.frames.len(), VENUE_MARKET_CAPACITY);
    assert!(pending.acknowledge(last + 1).is_err());
    pending.acknowledge(last).unwrap();
    assert_eq!(pending.wire_bytes, 0);
    assert!(pending.issue(last + 1, tiny.clone(), "BTCUSDT", 4, false).is_err());
    pending.issue(last + 1, tiny.clone(), "ETHUSDT", 4, false).unwrap();
    assert!(pending.issue(last + 2, tiny.clone(), "BTCUSDT", 3, true).is_err());
    pending.issue(last + 2, tiny.clone(), "BTCUSDT", 4, true).unwrap();
    pending.acknowledge(last + 2).unwrap();
    let legal_max_frame = Arc::<[u8]>::from(vec![42; MAX_FRAME_BYTES]);
    pending.issue(last + 3, legal_max_frame, "BTCUSDT", 4, false).unwrap();
    assert_eq!(pending.wire_bytes, VENUE_MARKET_BYTES);
    assert!(pending.issue(last + 4, tiny.clone(), "BTCUSDT", 5, false).is_err());
    pending.acknowledge(last + 3).unwrap();
    assert!(pending.issue(last + 4, tiny.clone(), "BTCUSDT", 5, false).is_err());
    pending.issue(last + 4, tiny, "BTCUSDT", 6, false).unwrap();
    assert_eq!(pending.capacity_rejections, 2);
    assert_eq!(pending.baseline_rejections, 3);
    println!("retained Venue market prefix frame peak={} wire byte peak={} final issued={}",
        pending.frames_peak, pending.wire_bytes_peak, pending.issued);
}

/// A controlled Venue accepts one framed connection at a time. An incomplete frame
/// retires just that socket. Other grants survive only on the same authenticated Venue
/// instance. An interrupted request is never retried.
#[derive(Debug)]
struct VenueChannel {
    markets: Mutex<PendingMarkets>,
    market_producer: Mutex<()>,
    closed: AtomicBool,
    confirmed: Option<Arc<std::sync::atomic::AtomicI64>>,
    current: Mutex<Option<Arc<Connection>>>,
    changed: Condvar,
    write_timeout: Duration,
}

impl VenueChannel {
    fn frame(&self, message: &Json, gate: &mut crate::gateway::FirstWrite<'_>) -> io::Result<()> {
        if let Some(cursor) = &self.confirmed {
            if message.get("type").and_then(Json::as_str) == Some(protocol::VENUE_MARKET) {
                return self.publish_market(message, cursor.load(Ordering::Acquire), gate);
            }
        }
        let body = match &self.confirmed {
            Some(cursor) => message.clone().set("report_ack", Json::int(cursor.load(Ordering::Acquire))).canonical_bytes(),
            None => message.canonical_bytes(),
        };
        if body.len() > MAX_FRAME_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "oversize venue frame"));
        }
        let deadline = Instant::now() + self.write_timeout;
        loop {
            let current = self.current.lock().map_err(|_| io::Error::other("venue connection lock"))?;
            let (current, _) = self.changed.wait_timeout_while(current,
                deadline.saturating_duration_since(Instant::now()),
                |slot| slot.as_ref().is_some_and(|s| s.retired.load(Ordering::Acquire)))
                .map_err(|_| io::Error::other("venue connection wait"))?;
            let socket = current.clone().ok_or(io::ErrorKind::NotConnected)?;
            drop(current);
            if socket.retired.load(Ordering::Acquire) && Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if socket.frame(&body, gate)? { return Ok(()); }
        }
    }

    fn publish_market(&self, message: &Json, report_ack: i64, gate: &mut crate::gateway::FirstWrite<'_>) -> io::Result<()> {
        // Only the market publication thread produces this ordered suffix. Release the
        // locks before socket I/O. A recovering socket sees the same suffix on handover.
        let _producer = self.market_producer.lock().map_err(|_| io::Error::other("market publication lock"))?;
        let (body, socket) = {
            let mut pending = self.markets.lock().map_err(|_| io::Error::other("market prefix lock"))?;
            if self.closed.load(Ordering::Acquire) { return Err(io::ErrorKind::NotConnected.into()); }
            let seq = pending.issued.checked_add(1).ok_or_else(|| io::Error::other("market sequence exhausted"))?;
            let bytes = message.clone().set("report_ack", Json::int(report_ack))
                .set("publication_sequence", Json::int(seq)).canonical_bytes();
            if bytes.len() > MAX_FRAME_BYTES { return Err(io::ErrorKind::InvalidInput.into()); }
            let body: Arc<[u8]> = bytes.into();
            let instrument = message.get("instrument").and_then(Json::as_str).unwrap_or("");
            let generation = message.int_field("source_generation").ok()
                .and_then(|value| u64::try_from(value).ok()).unwrap_or(0);
            let baseline = message.bool_field("new_liquidity_baseline").unwrap_or(false);
            pending.issue(seq, body.clone(), instrument, generation, baseline)?;
            let socket = self.current.lock().map_err(|_| io::Error::other("venue connection lock"))?.clone();
            (body, socket)
        };
        let socket = socket.ok_or(io::ErrorKind::NotConnected)?;
        if !socket.frame(&body, gate)? { return Err(io::ErrorKind::NotConnected.into()); }
        Ok(())
    }

    fn replace(&self, socket: Option<Arc<Connection>>) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = socket;
        self.changed.notify_all();
    }
}

impl Read for &Connection {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            self.driver.block_on(self.io.readable())?;
            match self.io.try_read(buffer) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

#[derive(Debug)]
pub struct TcpVenueTransport {
    perp_reduce_ioc: bool,
    stream: Arc<VenueChannel>,
    endpoint: String,
    logical_session: String,
}
impl TcpVenueTransport {
    /// Authenticated venue connection epoch exposed to the Gateway writer.
    fn capability(&self) -> String {
        writer_capability(&self.endpoint, &self.logical_session)
    }
}

/// Stable writer-capability identity: venue endpoint + authenticated logical venue session.
/// This is not a secret; it only names *which* connection epoch a STOP is addressed to.
pub fn writer_capability(endpoint: &str, logical_session: &str) -> String {
    format!("{endpoint}|{logical_session}")
}

impl VenueTransport for TcpVenueTransport {
    fn send_order(&self, message: &Json, first: &mut crate::gateway::FirstWrite<'_>) -> io::Result<()> {
        if message.get(myrmeon_core::native_order::NativeOrder::FIELD).is_some() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "TCP simulation has no venue-native order execution model"));
        }
        if message.get("perp_options").is_some() && !self.perp_reduce_ioc {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "venue did not negotiate constrained perpetual IOC"));
        }
        self.stream.frame(message, first)
    }

    fn endpoint(&self) -> String {
        self.endpoint.clone()
    }

    /// The Gateway writer adopts this at spawn and names it in STOP authority, so a STOP
    /// for a stale venue connection epoch is rejected rather than closing the live writer.
    fn capability(&self) -> String {
        TcpVenueTransport::capability(self)
    }
}

/// Client side of the controlled venue. Owns the write stream, the report reader and the
/// query/cancel reply demultiplexer.
pub struct VenueAdapter {
    pub multi_instrument: bool,
    pub fee_schedule: Option<(myrmeon_core::Bps, myrmeon_core::event::SpotFeePolicy)>,
    pub execution_binding: Option<Json>,
    pub perp_reduce_ioc: bool,
    stream: Arc<VenueChannel>,
    endpoint: String,
    logical_session: String,
    pending: Arc<Mutex<BTreeMap<String, PendingReply>>>,
    stop: Arc<AtomicBool>,
    reader: Option<thread::JoinHandle<()>>,
}

impl VenueAdapter {
    /// Connect, authenticate and start the report reader thread.
    ///
    /// `sink` receives every parsed report batch and every protocol error; the Service
    /// forwards these into its own event channel as `Event::VenueReport` /
    /// `Event::GatewayError`.
    pub fn connect(
        config: &VenueAdapterConfig,
        sink: Box<dyn Fn(VenueAdapterEvent) -> bool + Send>,
    ) -> Result<VenueAdapter> {
        let owner = myrmeon_platform::ipc::new_session_token();
        let mut wire_config = config.clone();
        wire_config.logical_session = format!("report-stream/{owner}/new");
        let (initial, welcome) = Connection::open(&wire_config)
            .map_err(|e| EconError::InvalidInput(format!("venue adapter connect: {e}")))?;
        let fee_schedule = welcome.get("fee_schedule").map(|row| -> Result<_> {
            Ok((myrmeon_core::Bps::new(row.int_field("taker_bps")?)?,
                myrmeon_core::event::SpotFeePolicy::read(row.get("spot_fees"))?))
        }).transpose()?;
        let confirmed = (welcome.get("report_stream").and_then(Json::as_str) == Some(owner.as_str()))
            .then(|| Arc::new(std::sync::atomic::AtomicI64::new(0)));
        let stream = Arc::new(VenueChannel {
            markets: Mutex::new(PendingMarkets::default()),
            market_producer: Mutex::new(()), closed: AtomicBool::new(false),
            confirmed: confirmed.clone(),
            current: Mutex::new(Some(initial.clone())), changed: Condvar::new(),
            write_timeout: initial.write_timeout,
        });
        let pending = Arc::new(Mutex::new(BTreeMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reader_pending = pending.clone();
        let reader_stop = stop.clone();
        let channel = stream.clone();
        let config_copy = config.clone();
        let identity = welcome.clone();
        let reader = thread::spawn(move || {
            let mut socket = initial;
            'read: loop {
                let result = reader_loop(&socket, &reader_pending, &reader_stop, &*sink, &channel);
                if reader_stop.load(Ordering::Acquire) || result.is_ok() { break; }
                let intentional = socket.retired.swap(true, Ordering::AcqRel);
                let _ = socket.interrupt.shutdown(Shutdown::Both);
                reader_pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
                if !intentional {
                    channel.replace(None);
                    if confirmed.is_none() {
                        sink(VenueAdapterEvent::Error { code: "VENUE_DISCONNECTED".into(), detail: "peer has no resumable report stream".into() });
                        break;
                    }
                    if !sink(VenueAdapterEvent::Link { connected: false }) { break; }
                }
                let mut retry = Duration::from_millis(50);
                loop {
                    if reader_stop.load(Ordering::Acquire) { break 'read; }
                    let mut next_config = config_copy.clone();
                    if let Some(cursor) = &confirmed {
                        next_config.logical_session = format!("report-stream/{owner}/{}", cursor.load(Ordering::Acquire));
                    }
                    // Limit teardown time even when a peer accepts TCP but stalls the handshake.
                    next_config.read_timeout_ms = next_config.read_timeout_ms.min(2000);
                    match Connection::open(&next_config) {
                        Ok((next, handshake)) => {
                            if !identity.str_field("venue_instance").is_ok_and(|s| !s.is_empty())
                                || ["venue_instance", "instrument_frames_v1", "fee_schedule", "execution_binding",
                                    "perp_reduce_ioc_v1", "report_stream", "liquidity_model"].iter()
                                    .any(|field| identity.get(field) != handshake.get(field)) {
                                sink(VenueAdapterEvent::Error { code: "VENUE_IDENTITY_CHANGED".into(), detail: "reconcile new venue instance".into() });
                                break 'read;
                            }
                            if let Some(cursor) = &confirmed {
                                match resume_stream(&next, &handshake, &channel, cursor, &reader_stop, &*sink) {
                                    Ok(()) => (),
                                    Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                                        sink(VenueAdapterEvent::Error { code: "VENUE_REPORT_PREFIX_INVALID".into(), detail: err.to_string() });
                                        break 'read;
                                    }
                                    Err(_) => {
                                        thread::sleep(retry);
                                        retry = (retry * 2).min(Duration::from_millis(750));
                                        continue;
                                    }
                                }
                            } else {
                                channel.replace(Some(next.clone()));
                            }
                            socket = next;
                            if !intentional && !sink(VenueAdapterEvent::Link { connected: true }) { break 'read; }
                            continue 'read;
                        }
                        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                            sink(VenueAdapterEvent::Error { code: "VENUE_IDENTITY_CHANGED".into(), detail: "session ownership was lost".into() });
                            break 'read;
                        }
                        Err(_) => {
                            // Re-authenticate with the old cursor. Never replay an order frame.
                            thread::sleep(retry);
                            retry = (retry * 2).min(Duration::from_millis(750));
                        }
                    }
                }
            }
            channel.closed.store(true, Ordering::Release);
            {
                let mut pending = channel.markets.lock().unwrap_or_else(|e| e.into_inner());
                pending.frames.clear();
                pending.wire_bytes = 0;
            }
            channel.replace(None);
        });
        Ok(VenueAdapter {
            fee_schedule,
            execution_binding: welcome.get("execution_binding").cloned(),
            multi_instrument: welcome.bool_field("instrument_frames_v1").unwrap_or(false),
            perp_reduce_ioc: welcome.bool_field("perp_reduce_ioc_v1").unwrap_or(false),
            stream,
            endpoint: config.addr.clone(),
            logical_session: format!("{}#{}", config.logical_session, myrmeon_platform::ipc::new_session_token()),
            pending,
            stop,
            reader: Some(reader),
        })
    }

    pub(crate) fn market_queue_metrics(&self) -> impl Fn() -> Json + Send + Sync + 'static {
        let channel = self.stream.clone();
        move || match channel.markets.try_lock() {
            Ok(pending) => pending.status_json(),
            Err(_) => Json::Null,
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Authenticated logical venue session of this connection epoch.
    pub fn logical_session(&self) -> &str {
        &self.logical_session
    }

    /// Writer capability that the Gateway writer binds its STOP authority to.
    pub fn capability(&self) -> String {
        writer_capability(&self.endpoint, &self.logical_session)
    }

    /// Actual-writer transport for the Gateway writer (shared write mutex).
    pub fn transport(&self) -> Arc<dyn VenueTransport> {
        Arc::new(TcpVenueTransport { stream: self.stream.clone(), endpoint: self.endpoint.clone(),
            logical_session: self.logical_session.clone(), perp_reduce_ioc: self.perp_reduce_ioc })
    }

    /// Publish one market snapshot to the venue before any order can arrive at the same
    /// logical time (same contract as the former inline `write_frame(venue_market)`).
    pub fn publish_instrument_market(&self, instrument: &str, sequence: u64, bids: &[Level], asks: &[Level], last_price: Option<Price>) -> Result<()> {
        self.write(&protocol::venue_market(sequence,bids,asks,last_price).set("instrument",Json::str(instrument)))
    }

    pub(crate) fn publish_execution_cut(
        &self,
        cut: &myrmeon_core::event::MarketCut,
        reference: myrmeon_core::ids::Digest,
        new_liquidity_baseline: bool,
    ) -> Result<()> {
        if cut.cut_ref.source_generation > i64::MAX as u64 || cut.cut_ref.apply_sequence > i64::MAX as u64 {
            return Err(EconError::InvalidInput("unrepresentable simulated market sequence".into()));
        }
        self.write(
            &protocol::venue_market(
                cut.cut_ref.apply_sequence,
                &cut.bids,
                &cut.asks,
                cut.last_price,
            )
            .set("instrument", Json::str(cut.instrument.as_str()))
            .set(
                "source_generation",
                Json::int(cut.cut_ref.source_generation as i64),
            )
            // The packet remains a complete, bounded image; this marks a verified
            // snapshot after a source discontinuity within the same generation.
            .set("new_liquidity_baseline", Json::Bool(new_liquidity_baseline))
            .set("execution_market_ref", Json::str(reference.hex())),
        )
    }

    pub fn publish_market(
        &self,
        seq: u64,
        bids: &[Level],
        asks: &[Level],
        last_price: Option<Price>,
    ) -> Result<()> {
        let message = protocol::venue_market(seq, bids, asks, last_price);
        self.write(&message)
    }

    /// The simulator replies on the same FIFO after every earlier order,
    /// market publication and report frame. Use a read-only query as the
    /// shutdown barrier, then join the only reader before publishing its cut.
    pub(crate) fn drain_reports(mut self) -> io::Result<()> {
        let key = format!("drain-{}", myrmeon_platform::ipc::new_session_token());
        let reply = self.query_order_with_timeout(&key, Duration::from_secs(5))
            .map_err(io::Error::other)?;
        if reply.client_order_id != key || reply.known {
            return Err(io::Error::other("simulator shutdown identity mismatch"));
        }
        self.stop.store(true, Ordering::Release);
        if let Some(socket) = self.stream.current.lock().map_err(|_| io::Error::other("venue channel"))?.as_ref() {
            let _ = socket.interrupt.shutdown(Shutdown::Both);
        }
        self.reader.take().ok_or_else(|| io::Error::other("venue reader missing"))?.join()
            .map_err(|_| io::Error::other("venue reader panicked"))
    }

    /// Controlled order-status query stub.
    pub fn query_order(&self, client_order_id: &str) -> Result<VenueQueryResult> {
        self.query_order_with_timeout(client_order_id, DEFAULT_RPC_TIMEOUT)
    }

    pub fn query_order_with_timeout(
        &self,
        client_order_id: &str,
        timeout: Duration,
    ) -> Result<VenueQueryResult> {
        let message = protocol::message(VENUE_QUERY)
            .set("client_order_id", Json::str(client_order_id.to_string()));
        let reply = self.request(client_order_id, PendingReply::Query, &message, timeout)?;
        if reply.str_field("type").unwrap_or("") != VENUE_QUERY_RESULT {
            return Err(EconError::InvalidInput(format!(
                "unexpected venue query reply: {}",
                reply.canonical_string()
            )));
        }
        Ok(VenueQueryResult {
            client_order_id: reply
                .str_field("client_order_id")
                .unwrap_or(client_order_id)
                .to_string(),
            known: reply.bool_field("known").unwrap_or(false),
            venue_order_id: reply
                .get("venue_order_id")
                .and_then(Json::as_str)
                .map(str::to_string),
            filled_qty: reply
                .str_field("filled_qty")
                .unwrap_or("0")
                .to_string(),
            trade_count: reply.int_field("trade_count").unwrap_or(0) as u64,
        })
    }

    /// Controlled cancel stub. IOC orders are terminal at submission in the controlled
    /// venue, so this only exercises the framed request/response seam.
    pub fn cancel_order(&self, client_order_id: &str) -> Result<VenueCancelResult> {
        self.cancel_order_with_timeout(client_order_id, DEFAULT_RPC_TIMEOUT)
    }

    pub fn cancel_order_with_timeout(
        &self,
        client_order_id: &str,
        timeout: Duration,
    ) -> Result<VenueCancelResult> {
        let message = protocol::message(VENUE_CANCEL)
            .set("client_order_id", Json::str(client_order_id.to_string()));
        let reply = self.request(client_order_id, PendingReply::Cancel, &message, timeout)?;
        if reply.str_field("type").unwrap_or("") != VENUE_CANCEL_RESULT {
            return Err(EconError::InvalidInput(format!(
                "unexpected venue cancel reply: {}",
                reply.canonical_string()
            )));
        }
        Ok(VenueCancelResult {
            client_order_id: reply
                .str_field("client_order_id")
                .unwrap_or(client_order_id)
                .to_string(),
            accepted: reply.bool_field("accepted").unwrap_or(false),
            reason: reply.str_field("reason").unwrap_or("").to_string(),
        })
    }

    fn request(
        &self,
        client_order_id: &str,
        slot: fn(mpsc::SyncSender<Json>) -> PendingReply,
        message: &Json,
        timeout: Duration,
    ) -> Result<Json> {
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| EconError::InvalidInput("venue reply table poisoned".into()))?;
            pending.insert(client_order_id.to_string(), slot(tx));
        }
        if let Err(err) = self.write(message) {
            self.forget(client_order_id);
            return Err(err);
        }
        match rx.recv_timeout(timeout) {
            Ok(reply) => {
                self.forget(client_order_id);
                Ok(reply)
            }
            Err(_) => {
                self.forget(client_order_id);
                Err(EconError::InvalidInput(format!(
                    "venue stub timeout for client order {client_order_id}"
                )))
            }
        }
    }

    fn forget(&self, client_order_id: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(client_order_id);
        }
    }

    fn write(&self, message: &Json) -> Result<()> {
        self.stream.frame(message, &mut |write| write())
            .map_err(|e| EconError::InvalidInput(format!("venue adapter write: {e}")))
    }
}

impl Drop for VenueAdapter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the socket reader before joining the connection owner.
        if let Some(socket) = self.stream.current.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = socket.interrupt.shutdown(Shutdown::Both);
        }
        if let Some(reader) = self.reader.take() { let _ = reader.join(); }
    }
}

// Recovery runs before the socket is made available to writers. A stopped/malformed
// peer must not keep shutdown or reconciliation waiting forever in the middle of a frame.
struct RecoveryReader<'a> { socket: &'a Connection, deadline: Instant }
impl Read for RecoveryReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            self.socket.driver.block_on(async {
                tokio::time::timeout_at(self.deadline.into(), self.socket.io.readable()).await?
            })?;
            match self.socket.io.try_read(buffer) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

fn resume_stream(socket: &Arc<Connection>, handshake: &Json, channel: &VenueChannel,
    cursor: &std::sync::atomic::AtomicI64, stop: &AtomicBool,
    sink: &dyn Fn(VenueAdapterEvent) -> bool) -> io::Result<()> {
    let invalid = |s| io::Error::new(io::ErrorKind::InvalidData, s);
    let read = || {
        if stop.load(Ordering::Acquire) { return Err(io::ErrorKind::ConnectionAborted.into()); }
        read_frame_from(&mut RecoveryReader { socket, deadline: Instant::now() + Duration::from_secs(2) })
            .map_err(io::Error::other)
    };
    let high = handshake.int_field("report_high").map_err(|_| invalid("missing venue report prefix"))?;
    if high < cursor.load(Ordering::Acquire) { return Err(invalid("regressed venue report prefix")); }
    while cursor.load(Ordering::Acquire) < high {
        let frame = read()?;
        deliver_reports(&frame, Some(cursor), sink).map_err(|_| invalid("invalid venue report suffix"))?;
    }
    let high = handshake.int_field("market_high").map_err(|_| invalid("missing market prefix"))?;
    let mut pending = channel.markets.lock().unwrap_or_else(|e| e.into_inner());
    pending.acknowledge(high).map_err(|_| invalid("invalid market prefix"))?;
    // Reapply only unapplied market images, including real depletion/replenishment.
    // Atomically hand over to the regular publication path when it catches up.
    while let Some(body) = pending.frames.front().map(|frame| frame.body.clone()) {
        let expected = pending.applied + 1;
        drop(pending);
        if stop.load(Ordering::Acquire) || !socket.frame(&body, &mut |write| write())? {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let ack = read()?;
        if ack.str_field("type").ok() != Some("VENUE_MARKET_ACK") || ack.int_field("sequence").ok() != Some(expected) {
            return Err(invalid("unconfirmed market suffix"));
        }
        pending = channel.markets.lock().unwrap_or_else(|e| e.into_inner());
        pending.acknowledge(expected)?;
    }
    channel.replace(Some(socket.clone()));
    Ok(())
}

fn deliver_reports(frame: &Json, cursor: Option<&std::sync::atomic::AtomicI64>, sink: &dyn Fn(VenueAdapterEvent) -> bool) -> io::Result<()> {
    if frame.str_field("type").ok() != Some(protocol::VENUE_REPORTS) { return Err(io::Error::other("expected venue reports")); }
    let next = if let Some(cursor) = cursor {
        let expected = cursor.load(Ordering::Acquire).checked_add(1).ok_or_else(|| io::Error::other("report cursor exhausted"))?;
        if frame.int_field("report_sequence").ok() != Some(expected) { return Err(io::Error::other("discontinuous venue report")); }
        Some((cursor, expected))
    } else { None };
    let reports = protocol::venue_reports_from(frame).map_err(io::Error::other)?;
    // This channel is simulated. Only the native receipt verifier supplies Polygon coordinates.
    if reports.iter().any(|report| report.claim_position.is_some()) {
        return Err(io::Error::other("Polygon position on simulated report channel"));
    }
    if !sink(VenueAdapterEvent::Reports(reports)) { return Err(io::Error::other("service stopped")); }
    if let Some((cursor, seq)) = next { cursor.store(seq, Ordering::Release); }
    Ok(())
}

#[test]
fn c8_simulated_frames_cannot_supply_native_positions_or_advance_the_cursor() {
    use myrmeon_core::event::{ClaimPosition, VenueReportKind};
    use myrmeon_core::fixed::{Cash, Price, Qty};
    use myrmeon_core::ids::{AccountId, AssetId, Digest, InstrumentId, VenueId};
    use myrmeon_core::time::{LogicalTime, TimelineId};
    use std::sync::atomic::AtomicI64;
    let row = VenueReport {
        claim_position: None,
        gross_quote: Some(Cash::parse("3").unwrap()),
        venue: VenueId::new("polymarket").unwrap(),
        account: AccountId::new("fixture").unwrap(),
        instrument: InstrumentId::new("PM.YES").unwrap(),
        venue_order_id: "venue-order".into(),
        client_order_id: "fixture-order".into(),
        native_trade_id: Some(format!("137:0x{:064x}:5", 51)),
        kind: VenueReportKind::Filled,
        qty: Qty::parse("10").unwrap(),
        price: Price::parse("0.3").unwrap(),
        fee: Cash::ZERO,
        fee_asset: AssetId::new("pUSD").unwrap(),
        time: LogicalTime::new(TimelineId::new("fixture").unwrap(), 100),
        provenance: "fixture".into(),
    };
    let mut forged = row.clone();
    forged.claim_position = Some(ClaimPosition { height: 42, log_index: 5, block_hash: Digest::of(b"block") });
    let frame = protocol::venue_reports(&[row.clone(), forged]).set("report_sequence", Json::int(1));
    let cursor = AtomicI64::new(0);
    for channel in [None, Some(&cursor)] {
        assert!(deliver_reports(&frame, channel, &|_| panic!("simulator delivered a native position")).is_err());
        assert_eq!(cursor.load(Ordering::Acquire), 0);
    }
    let valid = protocol::venue_reports(&[row]).set("report_sequence", Json::int(1));
    deliver_reports(&valid, Some(&cursor), &|_| true).unwrap();
    assert_eq!(cursor.load(Ordering::Acquire), 1);
}

fn reader_loop(
    mut stream: &Connection,
    pending: &Arc<Mutex<BTreeMap<String, PendingReply>>>,
    stop: &AtomicBool,
    sink: &dyn Fn(VenueAdapterEvent) -> bool,
    channel: &VenueChannel,
) -> io::Result<()> {
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        match read_frame_from(&mut stream) {
            Ok(value) => {
                let kind = value.str_field("type").unwrap_or("");
                match kind {
                    protocol::VENUE_REPORTS => {
                        if let Err(err) = deliver_reports(&value, channel.confirmed.as_deref(), sink) {
                            sink(VenueAdapterEvent::Error { code: "BAD_VENUE_REPORTS".into(), detail: err.to_string() });
                            return Err(err);
                        }
                    }
                    "VENUE_MARKET_ACK" if channel.confirmed.is_some() => {
                        let seq = value.int_field("sequence").map_err(io::Error::other)?;
                        channel.markets.lock().map_err(|_| io::Error::other("market prefix lock"))?.acknowledge(seq)?;
                    }
                    VENUE_QUERY_RESULT => route_stub_reply(&value, pending, false),
                    VENUE_CANCEL_RESULT => route_stub_reply(&value, pending, true),
                    protocol::ERROR => {
                        if !sink(VenueAdapterEvent::Error {
                            code: value.str_field("code").unwrap_or("ERROR").to_string(),
                            detail: value.str_field("detail").unwrap_or("").to_string(),
                        }) {
                            break;
                        }
                    }
                    _ => {
                        if !sink(VenueAdapterEvent::Error {
                            code: "UNEXPECTED_VENUE_MESSAGE".into(),
                            detail: kind.to_string(),
                        }) {
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                let _ = stream.interrupt.shutdown(Shutdown::Both);
                return Err(io::Error::other(error));
            }
        }
    }
    Ok(())
}

fn route_stub_reply(
    value: &Json,
    pending: &Arc<Mutex<BTreeMap<String, PendingReply>>>,
    cancel: bool,
) {
    let Some(client_order_id) = value.get("client_order_id").and_then(Json::as_str) else {
        return;
    };
    let Ok(mut pending) = pending.lock() else {
        return;
    };
    let Some(slot) = pending.remove(client_order_id) else {
        return;
    };
    match slot {
        PendingReply::Query(tx) if !cancel => {
            let _ = tx.send(value.clone());
        }
        PendingReply::Cancel(tx) if cancel => {
            let _ = tx.send(value.clone());
        }
        PendingReply::Query(tx) | PendingReply::Cancel(tx) => {
            // A reply that does not match the pending request kind must not strand or
            // misroute the waiter; answer it deterministically instead.
            let _ = tx.send(Json::object().set("type", Json::str("MISMATCH")));
        }
    }
}
