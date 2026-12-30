//! Verified TLS. No redirects, 0-RTT or automatic replay. Polymarket overlaps
//! setup by default. A slot belongs to a single client, credential revision and
//! purpose. Only fully consumed, explicitly framed successes can return.
//! Each new request is signed after checkout and crosses its own send gate.
use crate::gateway::FirstWrite;
use myrmeon_core::json::Json;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ureq_proto::client::state::RecvResponse;
use ureq_proto::client::{Call, RecvResponseResult, SendRequestResult};
use ureq_proto::http::{Method, Request};
use ureq_proto::BodyMode;
use zeroize::Zeroizing;

const MAX_BODY: usize = 4 * 1024 * 1024;

#[cfg(all(test, feature = "polymarket-native", feature = "client-range-fixtures"))]
mod latency_fixture;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn http_error(_: impl std::fmt::Display) -> io::Error {
    // HTTP errors may include a signed request target.
    invalid("invalid native venue HTTP framing")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProductionVenue {
    BinanceSpot,
    BinanceUsdM,
    Polymarket,
}

impl ProductionVenue {
    pub(crate) fn from_product(venue: &str, product: &str) -> Option<Self> {
        match (venue, product) {
            ("binance", "SPOT") => Some(Self::BinanceSpot),
            ("binance", "PERP") => Some(Self::BinanceUsdM),
            ("polymarket", "PREDICTION_CLAIM") => Some(Self::Polymarket),
            _ => None,
        }
    }

    pub(crate) fn host(self) -> &'static str {
        match self {
            Self::BinanceSpot => "api.binance.com",
            Self::BinanceUsdM => "fapi.binance.com",
            Self::Polymarket => "clob.polymarket.com",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Target {
    Controlled(SocketAddr),
    Production(ProductionVenue),
    AccountRead(ProductionVenue),
    BinancePortfolioRead,
}

impl Target {
    fn authority(self) -> String {
        match self {
            Self::Controlled(addr) => format!("localhost:{}", addr.port()),
            Self::Production(venue) | Self::AccountRead(venue) => venue.host().into(),
            Self::BinancePortfolioRead => ProductionVenue::BinanceSpot.host().into(),
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Controlled(addr) => addr.to_string(),
            Self::Production(venue) | Self::AccountRead(venue) => venue.host().into(),
            Self::BinancePortfolioRead => ProductionVenue::BinanceSpot.host().into(),
        }
    }

    fn connect(self, timeout: Duration) -> io::Result<(TcpStream, &'static str)> {
        match self {
            Self::Controlled(address) if address.ip().is_loopback() => {
                Ok((TcpStream::connect_timeout(&address, timeout)?, "localhost"))
            }
            Self::Controlled(_) => Err(io::ErrorKind::PermissionDenied.into()),
            Self::Production(venue) | Self::AccountRead(venue) => {
                let host = venue.host();
                crate::exchange_network::connect(host, 443, timeout).map(|stream| (stream, host))
            }
            Self::BinancePortfolioRead => {
                let host = ProductionVenue::BinanceSpot.host();
                crate::exchange_network::connect(host, 443, timeout).map(|stream| (stream, host))
            }
        }
    }
}

impl ProductionVenue {
    pub(crate) fn validate_config(self, venue: &myrmeon_core::json::Json) -> myrmeon_core::error::Result<()> {
        use myrmeon_core::error::EconError;
        let adapter = match self {
            Self::BinanceSpot | Self::BinanceUsdM => "BINANCE_NATIVE_LIVE",
            Self::Polymarket => "POLYMARKET_NATIVE_LIVE",
        };
        if venue.str_field("adapter")? != adapter || crate::credentials::Reference::parse(venue)?.is_none() {
            return Err(EconError::Unsupported("LIVE requires the matching official adapter and a vault credential revision"));
        }
        for key in venue.as_object().ok_or(EconError::Unsupported("invalid venue configuration"))?.keys() {
            let common = matches!(key.as_str(), "adapter" | "credential_ref" | "credential_revision" | "timeout_ms");
            let specific = match self {
                Self::Polymarket => matches!(key.as_str(), "claims" | "polygon_rpc_url" | "reconciliation_poll_ms"),
                _ => key == "recv_window_ms",
            };
            if !common && !specific { return Err(EconError::InvalidInput(format!("unsupported official venue setting {key}"))); }
        }
        Ok(())
    }

    pub(crate) fn permits_order(self, method: &Method, target: &str) -> bool {
        let path = target.split('?').next().unwrap_or("");
        match self {
            Self::BinanceSpot => match *method {
                Method::POST => matches!(path,
                    "/api/v3/order" | "/api/v3/sor/order" | "/api/v3/orderList/oco" | "/api/v3/orderList/oto" | "/api/v3/orderList/otoco"),
                Method::DELETE => matches!(path, "/api/v3/order" | "/api/v3/orderList"),
                _ => false,
            },
            Self::BinanceUsdM => matches!(*method, Method::POST | Method::DELETE)
                && matches!(path, "/fapi/v1/order" | "/fapi/v1/algoOrder"),
            Self::Polymarket => matches!(*method, Method::POST | Method::DELETE) && target == "/order",
        }
    }
    fn permits_account_read(self, method: &Method, target: &str, body: &[u8]) -> bool {
        if *method != Method::GET || !body.is_empty() { return false; }
        let path = target.split('?').next().unwrap_or("");
        match self {
            Self::BinanceSpot => matches!(path, "/api/v3/account" | "/api/v3/account/commission"),
            Self::BinanceUsdM => matches!(path, "/fapi/v3/balance" | "/fapi/v3/positionRisk" | "/fapi/v1/positionSide/dual" | "/fapi/v1/multiAssetsMargin" | "/fapi/v1/commissionRate"),
            // Account reads are allowlisted deliberately. `/data/wallet-open-orders` is
            // read-only and used only to report collateral locked by resting orders.
            Self::Polymarket => matches!(path,
                "/auth/derive-api-key" | "/auth/api-keys" | "/balance-allowance" | "/data/wallet-open-orders"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Options { warm: bool, reads: bool, writes: bool }

fn options_for(target: Target, enabled: impl Fn(&str) -> bool) -> Options {
    let prefix = match target {
        Target::Controlled(addr) if addr.ip().is_loopback() => "MYRMEON_LOOPBACK_",
        Target::Production(_) => "MYRMEON_EXEC_TLS_",
        _ => return Options::default(),
    };
    let flag = |key: &str| enabled(&format!("{prefix}{key}"));
    Options { warm: flag("PRECONNECT"), reads: flag("REUSE_READS"), writes: flag("REUSE_WRITES") }
}

fn options(target: Target) -> Options {
    options_for(target, |key| std::env::var(key).as_deref() == Ok("1"))
}

/// One unused TLS connection per execution client. No order, signature,
/// account, credential or application data enters the handshake worker.
pub(crate) struct Standby {
    eager: bool,
    refill: std::sync::mpsc::SyncSender<Instant>,
    last_order: std::sync::Mutex<Option<Instant>>,
    ready: Arc<std::sync::Mutex<Option<Session>>>,
}
impl Standby {
    fn start(http: &Http) -> Option<Self> {
        let eager = options(http.target).warm;
        let demand = match http.target {
            Target::Production(ProductionVenue::Polymarket) => std::env::var_os("MYRMEON_EXEC_TLS_PRECONNECT").is_none(),
            Target::Controlled(addr) if addr.ip().is_loopback() => std::env::var("MYRMEON_LOOPBACK_DEMAND_TLS").as_deref()==Ok("1"),
            _ => false,
        };
        if !eager && !demand { return None; }
        let (refill, rx) = std::sync::mpsc::sync_channel::<Instant>(1);
        let ready = Arc::new(std::sync::Mutex::new(None));
        let slot = ready.clone();
        let (target, tls, timeout) = (http.target, http.tls.clone(), http.timeout);
        std::thread::Builder::new().name("execution-preconnect".into()).spawn(move || {
            while let Ok(mut due) = rx.recv() {
                // One speculative setup at most. A preflight or changed
                // cadence supersedes the timer. Disconnect cancels the wait.
                while let Some(left) = due.checked_duration_since(Instant::now()) {
                    match rx.recv_timeout(left) {
                        Ok(next) => due = next,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if slot.lock().unwrap().is_some() { continue; }
                if let Ok(session) = Http::handshake(target, tls.clone(), timeout) {
                    *slot.lock().unwrap() = Some(session);
                }
            }
        }).ok()?;
        if eager { let _ = refill.try_send(Instant::now()); }
        Some(Self { eager, refill, ready, last_order: Default::default() })
    }
    fn next_setup(&self, now: Instant) -> Instant {
        // Measure every placement, including reuse hits. A gap between
        // standby checkouts alone would mistake frequent reuse for idle time.
        let previous = self.last_order.lock().ok().and_then(|mut last| last.replace(now));
        match previous.map(|t| now.saturating_duration_since(t)) {
            Some(gap) if (25..=120).contains(&gap.as_secs()) => now + gap - Duration::from_secs(5),
            _ => now,
        }
    }
    fn take(&self, timeout: Duration, due: Instant) -> Option<Session> {
        let session = self.ready.lock().ok()?.take();
        if self.eager { let _ = self.refill.try_send(due); }
        session.and_then(|s| s.checkout(timeout))
    }
}

// A peer can close after checkout. A later failure is never retried here.
type ReadSlot = Arc<std::sync::Mutex<Option<Session>>>;
fn checkout(slot: &ReadSlot, timeout: Duration) -> Option<Session> {
    let candidate = slot.lock().ok()?.take();
    candidate?.checkout(timeout)
}

pub(crate) struct Http {
    pub write_slot: std::sync::OnceLock<Option<ReadSlot>>,
    pub read_slot: std::sync::OnceLock<Option<ReadSlot>>,
    pub standby: std::sync::OnceLock<Option<Standby>>,
    pub target: Target,
    pub tls: Arc<ClientConfig>,
    pub runtime: tokio::runtime::Runtime,
    pub timeout: Duration,
}

struct TimedSocket {
    stream: TcpStream,
    deadline: Instant,
}

impl TimedSocket {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}

impl Read for TimedSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}

impl Write for TimedSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Session {
    born: Instant,
    checked_out: bool,
    requests: u16,
    tls: ClientConnection,
    socket: TimedSocket,
}

// The owning writer handles exactly one synchronous attempt at a time.
// Carried into the existing async latency log, never the economic journal.
#[derive(Clone, Copy, Default)]
pub(crate) struct Preparation {
    pub path: &'static str,
    pub allowance_ns: Option<i64>,
    pub identity_ns: Option<i64>,
    pub connect_ns: i64,
    pub signing_ns: i64,
    pub encode_ns: i64,
}
thread_local! {
    static CURRENT: std::cell::Cell<(Preparation, Option<Instant>)> = const {
        std::cell::Cell::new((Preparation { path: "", allowance_ns: None, identity_ns: None, connect_ns: 0, signing_ns: 0, encode_ns: 0 }, None))
    };
}
pub(crate) fn record_preflight(start: Instant, identity: bool) {
    CURRENT.with(|slot| {
        let (mut prep, when)=slot.get();
        if identity { prep.identity_ns=Some(elapsed(start)); } else { prep.allowance_ns=Some(elapsed(start)); }
        slot.set((prep,when));
    });
}
pub(crate) fn take_preparation() -> Preparation {
    CURRENT.with(|slot| slot.take().0)
}
fn elapsed(start: Instant) -> i64 { start.elapsed().as_nanos().min(i64::MAX as u128) as i64 }

impl Session {
    fn checkout(mut self, timeout: Duration) -> Option<Self> {
        if self.requests >= 64 || self.born.elapsed() >= Duration::from_secs(30)
            || self.tls.wants_write() { return None; }
        self.socket.stream.set_nonblocking(true).ok()?;
        self.quiet(self.requests==0)?;
        self.socket.stream.set_nonblocking(false).ok()?;
        self.checked_out = true;
        self.socket.deadline = Instant::now().checked_add(timeout)?;
        Some(self)
    }

    fn quiet(&mut self, unused: bool) -> Option<()> {
        // New TLS 1.3 sessions can receive post-handshake tickets while the
        // independent allowance read runs. Consume only complete control records.
        // Never drain a reused socket or accept unsolicited application data.
        if unused && self.tls.protocol_version()==Some(rustls::ProtocolVersion::TLSv1_3) {
            for _ in 0..4 {
                let mut header=[0u8;5];
                match self.socket.stream.peek(&mut header) {
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock => break,
                    Ok(5) if header[0]==23 => (),
                    _ => return None,
                }
                let n=5+usize::from(u16::from_be_bytes([header[3],header[4]]));
                if n>16645 {return None;}
                let mut record=vec![0;n];
                self.socket.stream.read_exact(&mut record).ok()?;
                let mut buf=&record[..];
                while !buf.is_empty() {
                    if self.tls.read_tls(&mut buf).ok()?==0 {return None;}
                    let state=self.tls.process_new_packets().ok()?;
                    if state.peer_has_closed() || state.plaintext_bytes_to_read()!=0 || self.tls.wants_write() {return None;}
                }
            }
        }
        if !matches!(self.socket.stream.peek(&mut [0; 1]), Err(ref e)
            if e.kind() == io::ErrorKind::WouldBlock) { return None; }
        Some(())
    }
}

pub(crate) struct Pending {
    return_slot: Option<ReadSlot>,
    pooled_placement: bool,
    session: Session,
    call: Call<RecvResponse>,
}

pub(crate) struct Response {
    pub reused: bool,
    pub status: u16,
    pub body: Json,
    pub retry_after: Option<Duration>,
}

impl Http {
    pub(crate) fn production(venue: ProductionVenue, timeout: Duration) -> io::Result<Self> {
        let client = Self::with_public_roots(Target::Production(venue), timeout)?;
        client.standby.get_or_init(|| Standby::start(&client));
        Ok(client)
    }

    pub(crate) fn account_read(venue: ProductionVenue, timeout: Duration) -> io::Result<Self> {
        Self::with_public_roots(Target::AccountRead(venue), timeout)
    }

    pub(crate) fn binance_portfolio_read(timeout: Duration) -> io::Result<Self> {
        Self::with_public_roots(Target::BinancePortfolioRead, timeout)
    }

    fn with_public_roots(target: Target, timeout: Duration) -> io::Result<Self> {
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let mut tls = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions().map_err(io::Error::other)?
            .with_root_certificates(roots).with_no_client_auth();
        tls.enable_early_data = false;
        tls.resumption = rustls::client::Resumption::disabled();
        Ok(Self {
            standby: Default::default(), read_slot: Default::default(), write_slot: Default::default(), target, tls: Arc::new(tls),
            runtime: tokio::runtime::Builder::new_multi_thread().worker_threads(1)
                .enable_all().build()?,
            timeout,
        })
    }

    fn handshake(target: Target, tls_config: Arc<ClientConfig>, timeout: Duration) -> io::Result<Session> {
        let deadline = Instant::now() + timeout;
        let (stream, name) = target.connect(timeout)?;
        stream.set_nodelay(true)?;
        let mut socket = TimedSocket { stream, deadline };
        let mut tls =
            ClientConnection::new(tls_config, ServerName::try_from(name).map_err(io::Error::other)?)
                .map_err(io::Error::other)?;
        while tls.is_handshaking() || tls.wants_write() {
            tls.complete_io(&mut socket)?;
        }
        Ok(Session { born: Instant::now(), checked_out: false, requests: 0, tls, socket })
    }

    pub fn connect(&self) -> io::Result<Session> {
        Self::handshake(self.target, self.tls.clone(), self.timeout)
    }
    fn reads(&self) -> Option<&ReadSlot> {
        self.read_slot.get_or_init(|| options(self.target).reads.then(ReadSlot::default)).as_ref()
    }
    fn writes(&self) -> Option<&ReadSlot> {
        self.write_slot.get_or_init(|| options(self.target).writes.then(ReadSlot::default)).as_ref()
    }
    pub(crate) fn connect_read(&self) -> io::Result<Session> {
        if let Some(s) = self.reads().and_then(|slot| checkout(slot, self.timeout)) { return Ok(s); }
        self.connect()
    }
    // Start TLS only. No request or credential before the final writer fence.
    pub(crate) fn overlap_order_handshake(&self) {
        if let Some(w) = self.standby.get_or_init(|| Standby::start(self)) {
            if let Ok(mut slot) = w.ready.try_lock() {
                if slot.as_ref().is_some_and(|s|s.born.elapsed() >= Duration::from_secs(25)) { slot.take(); }
                if slot.is_none() { let _ = w.refill.try_send(Instant::now()); }
            }
        }
    }
    pub(crate) fn connect_order(&self) -> io::Result<Session> {
        let begin = Instant::now();
        let standby = self.standby.get_or_init(|| Standby::start(self)).as_ref();
        let due = standby.filter(|w| w.eager).map_or(begin, |w| w.next_setup(begin));
        let (session, path) = if let Some(s) = self.writes().and_then(|slot| checkout(slot, self.timeout)) {
            (s, "REUSED")
        } else if let Some(s) = standby.and_then(|w| w.take(self.timeout, due)) {
            (s, "STANDBY")
        } else {
            (self.connect()?, "FRESH")
        };
        CURRENT.with(|slot| slot.set((Preparation { path, connect_ns: elapsed(begin), ..slot.get().0 }, Some(Instant::now()))));
        Ok(session)
    }

    pub fn send(
        &self,
        session: Session,
        method: Method,
        path: &str,
        query: &str,
        key: &str,
        first: Option<&mut FirstWrite<'_>>,
    ) -> io::Result<Pending> {
        let target = Zeroizing::new(format!("{path}?{query}"));
        self.send_application(session, method, &target,
            &[("X-MBX-APIKEY", key)], &[], first)
    }

    pub(crate) fn send_application(
        &self,
        mut session: Session,
        method: Method,
        target: &str,
        headers: &[(&str,&str)],
        body: &[u8],
        mut first: Option<&mut FirstWrite<'_>>,
    ) -> io::Result<Pending> {
        let encoding = first.is_some().then(Instant::now);
        if let Target::AccountRead(venue) = self.target {
            if !venue.permits_account_read(&method, target, body) || first.is_some() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        if matches!(self.target, Target::BinancePortfolioRead)
            && (method != Method::GET || !body.is_empty() || first.is_some()
                || target.split('?').next() != Some("/sapi/v1/portfolio/account"))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if let Target::Production(site) = self.target {
            if method != Method::GET && !site.permits_order(&method, target) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        if first.is_none() && method != Method::GET {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !target.starts_with('/') { return Err(invalid("invalid request target")); }
        let read_slot = match (&method, first.is_some()) {
            (&Method::GET, false) if !target.starts_with("/auth/") => self.reads().cloned(),
            (&Method::POST, true) => self.writes().cloned(),
            _ => None,
        };
        session.requests += 1;
        let pooled_placement = method == Method::POST && read_slot.is_some();
        let mut builder = Request::builder().method(method)
            .uri(format!("https://{}{target}", self.target.authority()))
            .header("Connection", if read_slot.is_some() { "keep-alive" } else { "close" }).header("Accept","application/json")
            .header("Content-Length",body.len());
        let mut head_len = 256usize.checked_add(target.len()).ok_or(io::ErrorKind::InvalidInput)?;
        for &(key,value) in headers {
            head_len = head_len.checked_add(key.len()).and_then(|n|n.checked_add(value.len()))
                .and_then(|n| n.checked_add(4)).ok_or(io::ErrorKind::InvalidInput)?;
            builder=builder.header(key,value);
        }
        let request = builder.body(()).map_err(http_error)?;
        let mut call = Call::new(request).map_err(http_error)?.proceed();
        let mut head = Zeroizing::new(vec![0u8; head_len]);
        let used = call.write(&mut head).map_err(http_error)?;
        let response = match call.proceed().map_err(http_error)? {
            Some(SendRequestResult::RecvResponse(call)) if body.is_empty() => call,
            Some(SendRequestResult::SendBody(mut call)) => {
                if !body.is_empty() { call.consume_direct_write(body.len()).map_err(http_error)?; }
                call.proceed().ok_or_else(||invalid("incomplete HTTP body"))?
            },
            _ => return Err(invalid("incomplete request headers")),
        };
        session.tls.writer().write_all(&head[..used])?;
        session.tls.writer().write_all(body)?;
        let mut ciphertext = Vec::new();
        while session.tls.wants_write() {
            session.tls.write_tls(&mut ciphertext)?;
        }
        if ciphertext.is_empty() {
            return Err(invalid("no TLS application record"));
        }
        if let Some(start) = encoding {
            CURRENT.with(|slot| {
                let (mut p, signed) = slot.get();
                if let Some(signed) = signed {
                    p.signing_ns = start.saturating_duration_since(signed).as_nanos().min(i64::MAX as u128) as i64;
                    p.encode_ns = elapsed(start);
                    slot.set((p, None));
                }
            });
        }
        let deadline = session.socket.deadline;
        session.socket.remaining()?;
        session.socket.stream.set_nonblocking(true)?;
        let io = {
            let _enter = self.runtime.enter();
            tokio::net::TcpStream::from_std(session.socket.stream.try_clone()?)?
        };
        let mut offset = 0;
        while offset < ciphertext.len() {
            if let Err(error) = self.runtime.block_on(async {
                tokio::time::timeout_at(deadline.into(), io.writable()).await?
            }) {
                // Notify the same capital fence immediately on an error
                // outside try_write. This callback cannot send bytes.
                if offset > 0 {
                    if let Some(gate) = first.as_mut() {
                        let _ = gate(&mut || Err(io::ErrorKind::TimedOut.into()));
                    }
                }
                return Err(error);
            }
            let result = if let Some(gate) = first.as_mut() {
                // Expose a positive prefix separately. Every remaining encrypted application
                // byte is governed by the same scoped STOP and expiry as the first byte.
                let end = if offset == 0 { 1 } else { ciphertext.len() };
                gate(&mut || {
                    // A response before this request is unsolicited. Nothing
                    // may leave this socket and the order is never replayed.
                    if offset == 0 && session.checked_out
                        && (session.born.elapsed() >= Duration::from_secs(30)
                            || session.quiet(session.requests == 1).is_none())
                    { return Err(invalid("checked-out connection expired or was not quiet")); }
                    io.try_write(&ciphertext[offset..end])
                })
            } else {
                io.try_write(&ciphertext[offset..])
            };
            match result {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    offset += n;
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(err) => return Err(err),
            }
        }
        drop(io);
        if let Err(error) = session.socket.stream.set_nonblocking(false) {
            if let Some(gate) = first.as_mut() {
                let _ = gate(&mut || Err(io::Error::other("socket mode transition")));
            }
            return Err(error);
        }
        session.socket.deadline = Instant::now() + self.timeout;
        Ok(Pending {
            return_slot: read_slot,
            pooled_placement,
            session,
            call: response,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderReader {
    Exchange,
    Polymarket,
    Binance,
    #[cfg(feature = "client-range-fixtures")]
    ControlledSpotPlacement,
    ControlledSpotHistory,
    NativeSpotHistory,
}

impl Pending {
    pub fn read(self) -> io::Result<Response> {
        self.read_response(OrderReader::Exchange)
    }

    pub(crate) fn read_binance_order(self) -> io::Result<Response> {
        self.read_response(OrderReader::Binance)
    }

    #[cfg(feature = "client-range-fixtures")]
    pub(crate) fn read_controlled_spot_placement(self) -> io::Result<Response> {
        self.read_response(OrderReader::ControlledSpotPlacement)
    }

    pub(crate) fn read_native_spot_history(self) -> io::Result<Response> {
        self.read_response(OrderReader::NativeSpotHistory)
    }

    pub(crate) fn read_controlled_spot_history(self) -> io::Result<Response> {
        self.read_response(OrderReader::ControlledSpotHistory)
    }

    /// Single Polymarket placements always need the strict JSON envelope.
    /// The exchange metadata reader otherwise collapses duplicate fields.
    #[cfg(feature = "polymarket-native")]
    pub(crate) fn read_placement(self) -> io::Result<Response> {
        self.read_response(OrderReader::Polymarket)
    }

    fn read_response(mut self, reader: OrderReader) -> io::Result<Response> {
        let mut stream = rustls::Stream::new(&mut self.session.tls, &mut self.session.socket);
        let mut input = Zeroizing::new(Vec::new());
        let mut buffer = Zeroizing::new([0u8; 8192]);
        let response = loop {
            let (used, response) = self.call.try_response(&input, false).map_err(http_error)?;
            input.drain(..used);
            if let Some(response) = response {
                break response;
            }
            if used > 0 {
                continue;
            }
            if input.len() >= 32768 {
                return Err(invalid("oversize response headers"));
            }
            let n = stream.read(&mut buffer[..])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            input.extend_from_slice(&buffer[..n]);
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .map(Duration::from_secs);
        let Some(RecvResponseResult::RecvBody(mut body)) = self.call.proceed() else {
            return Err(invalid("missing native HTTP response body"));
        };
        let close_delimited = matches!(body.body_mode(), BodyMode::CloseDelimited);
        let mut result = Zeroizing::new(Vec::new());
        loop {
            let (used, n) = body.read(&input, &mut buffer[..]).map_err(http_error)?;
            if result.len() + n > MAX_BODY {
                return Err(invalid("oversize native HTTP response"));
            }
            result.extend_from_slice(&buffer[..n]);
            input.drain(..used);
            if body.can_proceed() && !close_delimited {
                break;
            }
            if used != 0 {
                continue;
            }
            if input.len() >= 32768 {
                return Err(invalid("oversize HTTP chunk framing"));
            }
            let n = stream.read(&mut buffer[..])?;
            if n == 0 {
                if close_delimited {
                    break;
                }
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            input.extend_from_slice(&buffer[..n]);
        }
        let text = std::str::from_utf8(&result).map_err(http_error)?;
        #[cfg(feature = "client-range-fixtures")]
        let placement = reader == OrderReader::ControlledSpotPlacement;
        #[cfg(not(feature = "client-range-fixtures"))]
        let placement = false;
        let strict_spot = placement && (200..300).contains(&status);
        let native_history = reader == OrderReader::NativeSpotHistory;
        let strict_spot = strict_spot || reader == OrderReader::ControlledSpotHistory || native_history;
        let mut json = match reader {
            _ if strict_spot => {
                let h = response.headers();
                // The native GET reader also accepts a fully consumed single
                // chunked body. The legacy counted and placement contracts
                // still require exactly one matching Content-Length.
                let sized = !h.contains_key("transfer-encoding")
                    && h.get_all("content-length").iter().count() == 1
                    && h.get("content-length").and_then(|v| v.to_str().ok()?.parse::<usize>().ok()) == Some(result.len());
                let chunked = native_history && !h.contains_key("content-length")
                    && h.get_all("transfer-encoding").iter().count() == 1
                    && h.get("transfer-encoding").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"chunked"));
                if (!native_history && status != 200) || close_delimited || h.contains_key("content-range")
                    || h.contains_key("content-encoding") || h.contains_key("trailer") || h.contains_key("upgrade")
                    || !(sized || chunked) {
                    return Err(invalid("incomplete controlled Spot response"));
                }
                Json::parse(text).map_err(|_| invalid("invalid controlled Spot response"))?
            }
            OrderReader::Polymarket => Json::parse(text).map_err(|_| invalid("invalid CLOB placement JSON"))?,
            _ => exchange_document(text)?,
        };
        // A map can hide a duplicate carrying a child ID or nonzero fills.
        // Recheck only Binance denial candidates. Ordinary exchange responses
        // retain the decimal-preserving decoder and metadata conventions.
        let denial = (reader == OrderReader::Binance || placement) && (json.get("code").is_some()
            || json.get("status").and_then(Json::as_str) == Some("REJECTED")
            || json.get("algoStatus").and_then(Json::as_str) == Some("REJECTED"));
        if denial {
            json = Json::parse(text).map_err(|_| invalid("invalid Binance order response"))?;
        }
        // No pipelining. A second buffered reply cannot be attributed to this order.
        // List placements use the exchange reader. The outbound method
        // and selected placement cache determine the receipt obligation.
        let reusable_order = self.pooled_placement
            && matches!(reader, OrderReader::Binance | OrderReader::Exchange);
        if reusable_order && !denial {
            json = Json::parse(text).map_err(|_| invalid("ambiguous pooled Binance response"))?;
        }
        let strict = denial || strict_spot || reader == OrderReader::Polymarket || reusable_order;
        if strict
            && (!input.is_empty() || matches!(self.session.tls.reader().read(&mut [0u8; 1]), Ok(1)))
        {
            return Err(invalid("unexpected bytes after native order response"));
        }
        // Explicitly framed, successful, single responses only. Never pool
        // EOF-delimited, ambiguous, unsolicited, or partially consumed data.
        let reused = self.session.requests > 1;
        if let Some(slot) = self.return_slot {
            let h = response.headers();
            if status == 200 && input.is_empty() && !close_delimited
                && response.version() == ureq_proto::http::Version::HTTP_11
                && !h.contains_key("upgrade") && !h.contains_key("trailer")
                && !h.contains_key("transfer-encoding")
                && h.get_all("connection").iter().count() == 1
                && h.get("connection").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"keep-alive"))
                && h.get_all("content-length").iter().count() == 1
                && h.get("content-length").and_then(|v| v.to_str().ok()?.parse::<usize>().ok()) == Some(result.len())
                && matches!(self.session.tls.reader().read(&mut [0u8;1]),
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock)
            {
                if let Ok(mut ready) = slot.lock() { *ready = Some(self.session); }
            }
        }
        Ok(Response {
            reused, status,
            body: json,
            retry_after,
        })
    }
}

/// Public exchange metadata uses decimal JSON tokens. Preserve the spelling and
/// precision of those numbers without weakening the canonical financial IPC parser.
pub(crate) fn public_document(agent: &ureq::Agent, url: &str) -> io::Result<Json> {
    let text = agent.get(url).call().and_then(|mut r| r.body_mut().read_to_string())
        .map_err(|_| io::Error::other("public exchange metadata unavailable"))?;
    exchange_document(&text)
}

fn exchange_document(text: &str) -> io::Result<Json> {
    fn exact(value: serde_json::Value) -> Json {
        use serde_json::Value;
        match value {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(b),
            Value::String(s) => Json::str(s),
            Value::Number(n) => n.as_i64().map(Json::int).unwrap_or_else(|| Json::str(n.to_string())),
            Value::Array(xs) => Json::array(xs.into_iter().map(exact).collect()),
            Value::Object(xs) => Json::Object(xs.into_iter().map(|(k,v)| (k,exact(v))).collect()),
        }
    }
    serde_json::from_str(text).map(exact).map_err(|_| invalid("invalid exchange JSON"))
}

#[cfg(test)]
mod official_scope_tests {
    use super::*;
    #[test]
    fn usd_m_algo_writes_are_scoped_to_the_single_order_endpoint() {
        use ProductionVenue::*;
        for method in [Method::POST, Method::DELETE] {
            assert!(BinanceUsdM.permits_order(&method, "/fapi/v1/algoOrder?clientAlgoId=local"));
            assert!(!BinanceUsdM.permits_order(&method, "/fapi/v1/algoOpenOrders"));
            assert!(!BinanceSpot.permits_order(&method, "/fapi/v1/algoOrder"));
            assert!(!BinanceUsdM.permits_account_read(&method, "/fapi/v1/algoOrder", b""));
            assert!(!Polymarket.permits_order(&method, "/fapi/v1/algoOrder"));
        }
    }

    #[test]
    fn commission_reads_are_get_only_and_product_specific() {
        use ProductionVenue::*;
        for (venue, other, path) in [
            (BinanceSpot, BinanceUsdM, "/api/v3/account/commission?symbol=BTCUSDT"),
            (BinanceUsdM, BinanceSpot, "/fapi/v1/commissionRate?symbol=BTCUSDT"),
        ] {
            assert!(venue.permits_account_read(&Method::GET, path, b""));
            assert!(!other.permits_account_read(&Method::GET, path, b""));
            assert!(!venue.permits_account_read(&Method::POST, path, b""));
            assert!(!venue.permits_account_read(&Method::DELETE, path, b""));
            assert!(!venue.permits_account_read(&Method::GET, path, b"{}"));
        }
    }

    #[test]
    fn official_hosts_and_credential_purposes_do_not_overlap() {
        let sites=[(ProductionVenue::BinanceSpot,"BINANCE_NATIVE_LIVE","/api/v3/order","/api/v3/account"),
            (ProductionVenue::BinanceUsdM,"BINANCE_NATIVE_LIVE","/fapi/v1/order","/fapi/v3/balance"),
            (ProductionVenue::Polymarket,"POLYMARKET_NATIVE_LIVE","/order","/balance-allowance")];
        for (site,adapter,order,read) in sites {
            let venue=Json::object().set("adapter",Json::str(adapter)).set("credential_ref",Json::str("local-account")).set("credential_revision",Json::int(2));
            site.validate_config(&venue).unwrap();
            for field in ["addr","ca_der","fixture_credentials","base_url"] { assert!(site.validate_config(&venue.clone().set(field,Json::str("local"))).is_err()); }
            assert!(site.permits_order(&Method::POST,order));
            assert!(site.permits_order(&Method::DELETE,order));
            assert!(!site.permits_order(&Method::POST,"/withdraw"));
            assert!(site.permits_account_read(&Method::GET,read,b""));
            assert!(!site.permits_account_read(&Method::POST,order,b""));
            assert!(!site.permits_account_read(&Method::DELETE,order,b""));
            assert!(!site.permits_account_read(&Method::GET,order,b""));
            assert!(!site.permits_account_read(&Method::GET,read,b"{}"));
        }
    }
}

#[test]
fn tls_pool_options_isolate_authentication_and_controlled_endpoints() {
    let local = Target::Controlled("127.0.0.1:1234".parse().unwrap());
    let all = Options { warm: true, reads: true, writes: true };
    for site in [ProductionVenue::BinanceSpot, ProductionVenue::BinanceUsdM, ProductionVenue::Polymarket] {
        assert_eq!(options_for(Target::Production(site), |_| false), Options::default());
        assert_eq!(options_for(Target::Production(site), |n| n.starts_with("MYRMEON_EXEC_TLS_")), all);
        assert_eq!(options_for(Target::Production(site), |n| n.starts_with("MYRMEON_LOOPBACK_")), Options::default());
        assert_eq!(options_for(Target::AccountRead(site), |_| true), Options::default());
    }
    assert_eq!(options_for(local, |n| n.starts_with("MYRMEON_EXEC_TLS_")), Options::default());
    assert_eq!(options_for(Target::BinancePortfolioRead, |_| true), Options::default());
}
