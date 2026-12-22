use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use ureq_proto::http::Uri;

const SETTING: &str = "MYRMEON_EXCHANGE_PROXY";
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "MYRMEON_EXCHANGE_PROXY must be direct or http://host:port without credentials",
    )
}

fn proxy() -> io::Result<Option<String>> {
    let value = match std::env::var(SETTING) {
        Ok(v) => v,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(_) => return Err(invalid()),
    };
    if value == "direct" {
        return Ok(None);
    }
    let authority = value.strip_prefix("http://").ok_or_else(invalid)?;
    let parsed: ureq_proto::http::uri::Authority = authority.parse().map_err(|_| invalid())?;
    if authority.contains('@') || parsed.host().is_empty() || parsed.port_u16().unwrap_or(0) == 0 {
        return Err(invalid());
    }
    Ok(Some(authority.to_owned()))
}

pub fn http_proxy() -> io::Result<Option<ureq::Proxy>> {
    proxy()?
        .map(|p| ureq::Proxy::new(&format!("http://{p}")).map_err(|_| invalid()))
        .transpose()
}

// ---------------------------------------------------------------------------
// Bounded DNS resolver pool (A07 absolute deadline covers address lookup too)
// ---------------------------------------------------------------------------
//
// `std`'s resolver (`to_socket_addrs`) is a blocking OS call; Rust cannot cancel a
// stuck `getaddrinfo`, so a timed-out lookup leaves its OS worker alive until the
// OS returns. That OS-level cancellation is an explicit residual boundary and is
// NOT solved here. What this pool does guarantee:
//   * a fixed maximum number of concurrent OS lookups: a stalled resolver can only
//     hold `DNS_MAX_OUTSTANDING` threads, and an attempted lookup beyond that fails
//     closed immediately instead of creating unbounded threads/jobs;
//   * the caller's absolute deadline is never extended: a lookup answering after the
//     deadline is dropped and can never be used for a connection;
//   * no join and no unbounded wait: the awaiting side uses `recv_timeout` and the
//     worker detaches; a late answer is counted, not consumed;
//   * no caching or cross-attempt reuse: every attempt gets a fresh channel + deadline,
//     so a late answer cannot be attributed to a later connection generation.
const DNS_MAX_OUTSTANDING: usize = 4;

#[derive(Debug, Default)]
struct ResolverMetrics {
    outstanding: AtomicUsize,
    peak_outstanding: AtomicUsize,
    lookups: AtomicUsize,
    deadline_timeouts: AtomicUsize,
    late_answers: AtomicUsize,
    pool_exhausted: AtomicUsize,
}

#[derive(Debug)]
struct ResolverPool {
    capacity: usize,
    free_slots: Mutex<usize>,
    metrics: ResolverMetrics,
}

impl ResolverPool {
    fn new(capacity: usize) -> Arc<ResolverPool> {
        let capacity = capacity.max(1);
        Arc::new(ResolverPool {
            capacity,
            free_slots: Mutex::new(capacity),
            metrics: ResolverMetrics::default(),
        })
    }

    /// Reserve one OS-lookup slot. Fail-closed: never waits or queues.
    fn acquire(self: &Arc<Self>) -> io::Result<ResolverPermit> {
        let mut free = self
            .free_slots
            .lock()
            .map_err(|_| io::Error::other("bounded DNS resolver pool poisoned"))?;
        if *free == 0 {
            self.metrics.pool_exhausted.fetch_add(1, Ordering::Relaxed);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "bounded DNS resolver pool exhausted by outstanding OS lookups",
            ));
        }
        *free -= 1;
        let outstanding = self.capacity - *free;
        drop(free);
        self.metrics.lookups.fetch_add(1, Ordering::Relaxed);
        self.metrics
            .outstanding
            .store(outstanding, Ordering::Relaxed);
        self.metrics
            .peak_outstanding
            .fetch_max(outstanding, Ordering::Relaxed);
        Ok(ResolverPermit { pool: Arc::clone(self) })
    }

    #[cfg(test)]
    fn snapshot(&self) -> ResolverSnapshot {
        ResolverSnapshot {
            capacity: self.capacity,
            outstanding: self.metrics.outstanding.load(Ordering::Relaxed),
            peak_outstanding: self.metrics.peak_outstanding.load(Ordering::Relaxed),
            lookups: self.metrics.lookups.load(Ordering::Relaxed),
            deadline_timeouts: self.metrics.deadline_timeouts.load(Ordering::Relaxed),
            late_answers: self.metrics.late_answers.load(Ordering::Relaxed),
            pool_exhausted: self.metrics.pool_exhausted.load(Ordering::Relaxed),
        }
    }
}

/// Returns the reserved slot when the OS lookup worker terminates (not when the
/// caller stops waiting: a stuck `getaddrinfo` keeps its slot, bounding threads).
struct ResolverPermit {
    pool: Arc<ResolverPool>,
}

impl Drop for ResolverPermit {
    fn drop(&mut self) {
        if let Ok(mut free) = self.pool.free_slots.lock() {
            *free += 1;
            let outstanding = self.pool.capacity - *free;
            self.pool.metrics.outstanding.store(outstanding, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolverSnapshot {
    capacity: usize,
    outstanding: usize,
    peak_outstanding: usize,
    lookups: usize,
    deadline_timeouts: usize,
    late_answers: usize,
    pool_exhausted: usize,
}

#[cfg(test)]
fn global_resolver_snapshot() -> ResolverSnapshot {
    global_resolver().snapshot()
}

fn global_resolver() -> &'static Arc<ResolverPool> {
    static POOL: OnceLock<Arc<ResolverPool>> = OnceLock::new();
    POOL.get_or_init(|| ResolverPool::new(DNS_MAX_OUTSTANDING))
}

/// Run one blocking OS lookup on a bounded, detached worker and wait for it only
/// until `deadline`. A late answer is dropped (and counted), never returned.
fn resolve_with<F>(pool: &Arc<ResolverPool>, deadline: Instant, lookup: F) -> io::Result<Vec<SocketAddr>>
where
    F: FnOnce() -> io::Result<Vec<SocketAddr>> + Send + 'static,
{
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero());
    let Some(remaining) = remaining else {
        pool.metrics.deadline_timeouts.fetch_add(1, Ordering::Relaxed);
        return Err(io::ErrorKind::TimedOut.into());
    };
    let permit = pool.acquire()?;
    let (answer_tx, answer_rx) = mpsc::channel::<io::Result<Vec<SocketAddr>>>();
    let worker_pool = Arc::clone(pool);
    // Deliberately detached: a stuck OS resolver call cannot be joined or killed.
    // The permit is moved into the worker and released only when the OS call returns.
    let worker = std::thread::Builder::new()
        .name("myrmeon-dns".into())
        .spawn(move || {
            let answer = lookup();
            // A caller that receives an answer may immediately start another lookup.
            drop(permit);
            if answer_tx.send(answer).is_err() {
                worker_pool
                    .metrics
                    .late_answers
                    .fetch_add(1, Ordering::Relaxed);
            }
        });
    let worker = match worker {
        Ok(worker) => worker,
        // A failed spawn drops the closure (and its permit) before returning.
        Err(error) => return Err(error),
    };
    drop(worker);
    let answer = match answer_rx.recv_timeout(remaining) {
        Ok(answer) => answer,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // Stop waiting; the detached worker's late answer is dropped/counted
            // and can never be used by this or a later attempt.
            drop(answer_rx);
            pool.metrics.deadline_timeouts.fetch_add(1, Ordering::Relaxed);
            return Err(io::ErrorKind::TimedOut.into());
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(io::Error::other(
                "bounded DNS resolver worker ended before answering",
            ))
        }
    }?;
    if Instant::now() >= deadline {
        pool.metrics.deadline_timeouts.fetch_add(1, Ordering::Relaxed);
        pool.metrics.late_answers.fetch_add(1, Ordering::Relaxed);
        return Err(io::ErrorKind::TimedOut.into());
    }
    if answer.is_empty() {
        return Err(io::ErrorKind::AddrNotAvailable.into());
    }
    Ok(answer)
}

/// Resolve a `host:port` route through the process-wide bounded pool under the
/// caller's absolute deadline. No result is cached or reused across attempts.
fn resolve_route(route: &str, deadline: Instant) -> io::Result<Vec<SocketAddr>> {
    let route = route.to_owned();
    resolve_with(global_resolver(), deadline, move || {
        route.to_socket_addrs().map(|addrs| addrs.collect())
    })
}

/// Public snapshot resolution shares the existing bounded OS lookup pool.
/// The Agent continues to own TCP, proxy CONNECT and TLS.
#[derive(Debug)]
pub(crate) struct BoundedHttpResolver;

impl ureq::unversioned::resolver::Resolver for BoundedHttpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        use ureq::unversioned::resolver::DefaultResolver;
        let route = uri.scheme().zip(uri.authority())
            .and_then(|(scheme, authority)| DefaultResolver::host_and_port(scheme, authority))
            .ok_or(ureq::Error::HostNotFound)?;
        let deadline = Instant::now().checked_add(*timeout.after)
            .ok_or(ureq::Error::Timeout(timeout.reason))?;
        let resolved = resolve_route(&route, deadline).map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut {
                ureq::Error::Timeout(timeout.reason)
            } else {
                error.into()
            }
        })?;
        let mut addrs = self.empty();
        for addr in resolved {
            if addrs.try_push(addr).is_err() {
                break;
            }
        }
        Ok(addrs)
    }
}

pub fn connect(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let proxy = proxy()?;
    connect_via(host, port, timeout, proxy.as_deref())
}

fn connect_via(host: &str, port: u16, timeout: Duration, proxy: Option<&str>) -> io::Result<TcpStream> {
    let end = Instant::now().checked_add(timeout).ok_or(io::ErrorKind::InvalidInput)?;
    connect_via_deadline(host, port, end, proxy)
}

fn connect_via_deadline(host: &str, port: u16, end: Instant, proxy: Option<&str>) -> io::Result<TcpStream> {
    connect_via_resolved(host, port, end, proxy, resolve_route)
}

/// One absolute `end` budget covers bounded address lookup + every connect attempt
/// + the optional proxy CONNECT handshake. A resolver that answers after `end` can
/// neither extend the budget nor start a late connection.
fn connect_via_resolved<F>(
    host: &str,
    port: u16,
    end: Instant,
    proxy: Option<&str>,
    resolve: F,
) -> io::Result<TcpStream>
where
    F: FnOnce(&str, Instant) -> io::Result<Vec<SocketAddr>>,
{
    let target = format!("{host}:{port}");
    let route = proxy.unwrap_or(&target);
    let remaining = || {
        end.checked_duration_since(Instant::now())
            .filter(|v| !v.is_zero())
            .ok_or(io::ErrorKind::TimedOut)
    };
    let mut last = io::Error::from(io::ErrorKind::AddrNotAvailable);
    for addr in resolve(route, end)? {
        let mut stream = match TcpStream::connect_timeout(&addr, remaining()?) {
            Ok(s) => s,
            Err(e) => {
                last = e;
                continue;
            }
        };
        if proxy.is_some() {
            let mut tunnel = DeadlineStream { stream, deadline: Some(end) };
            write!(tunnel, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n")?;
            let mut header = Vec::new();
            let mut buf = [0; 512];
            while !header.ends_with(b"\r\n\r\n") {
                let n = tunnel.read(&mut buf)?;
                if n == 0 || header.len() + n > 65536 {
                    return Err(io::Error::other("invalid proxy CONNECT response"));
                }
                header.extend_from_slice(&buf[..n]);
            }
            let line = header.split(|&c| c == b'\r').next().unwrap_or_default();
            let mut fields = line.split(|&c| c == b' ');
            if !matches!(fields.next(), Some(b"HTTP/1.1" | b"HTTP/1.0"))
                || fields.next() != Some(b"200".as_slice())
            {
                return Err(io::Error::other("proxy refused CONNECT"));
            }
            stream = tunnel.stream;
        }
        return Ok(stream);
    }
    Err(last)
}

// Only the connection handshake uses an absolute deadline. Steady-state reads
// continue to use the original per-operation timeout and the caller's reconnect contract.
// DNS is still the OS synchronous resolver; this code cannot cancel a stuck lookup.
#[derive(Debug)]
pub(crate) struct DeadlineStream {
    stream: TcpStream,
    deadline: Option<Instant>,
}
impl DeadlineStream {
    fn remaining(&self) -> io::Result<Option<Duration>> {
        self.deadline.map(|end| end.checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero()).ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))).transpose()
    }
    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> { self.stream.set_read_timeout(timeout) }
    pub(crate) fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> { self.stream.set_write_timeout(timeout) }
    pub(crate) fn set_nodelay(&self, on: bool) -> io::Result<()> { self.stream.set_nodelay(on) }
    pub(crate) fn try_clone(&self) -> io::Result<TcpStream> { self.stream.try_clone() }
    fn finish_handshake(&mut self, timeout: Duration) -> io::Result<()> {
        self.remaining()?;
        self.stream.set_read_timeout(Some(timeout))?;
        self.stream.set_write_timeout(Some(timeout))?;
        self.deadline = None;
        Ok(())
    }
}
impl Read for DeadlineStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if let Some(time) = self.remaining()? { self.stream.set_read_timeout(Some(time))?; }
        self.stream.read(bytes)
    }
}
impl Write for DeadlineStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(time) = self.remaining()? { self.stream.set_write_timeout(Some(time))?; }
        self.stream.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> { self.stream.flush() }
}

pub(crate) type PublicWebSocket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<DeadlineStream>>;

pub(crate) fn websocket(url: &str, timeout: Duration) -> io::Result<PublicWebSocket> {
    websocket_routed(url, timeout).map(|(socket, _)| socket)
}

pub(crate) fn websocket_routed(url: &str, timeout: Duration) -> io::Result<(PublicWebSocket, bool)> {
    let uri: Uri = url.parse().map_err(|_| io::Error::other("invalid websocket URL"))?;
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => return Err(io::Error::other("invalid websocket scheme")),
    };
    // Preserve the existing route policy: plain WS is direct, TLS optionally tunneled.
    let proxy = if tls { proxy()? } else { None };
    websocket_via(url, &uri, timeout, tls, proxy.as_deref()).map(|socket| (socket, proxy.is_some()))
}

fn websocket_via(url: &str, uri: &Uri, timeout: Duration, tls: bool, proxy: Option<&str>) -> io::Result<PublicWebSocket> {
    let end = Instant::now().checked_add(timeout).ok_or(io::ErrorKind::InvalidInput)?;
    let socket = connect_via_deadline(uri.host().ok_or_else(invalid)?,
        uri.port_u16().unwrap_or(if tls {443} else {80}), end, proxy)?;
    let socket = DeadlineStream { stream: socket, deadline: Some(end) };
    let (mut websocket, _) = tungstenite::client_tls(url, socket)
        .map_err(|_| io::Error::other("exchange websocket TLS or upgrade failed within connection budget"))?;
    match websocket.get_mut() {
        tungstenite::stream::MaybeTlsStream::Plain(s) => s.finish_handshake(timeout)?,
        tungstenite::stream::MaybeTlsStream::Rustls(s) => s.sock.finish_handshake(timeout)?,
        _ => return Err(io::Error::other("unsupported WS transport")),
    }
    Ok(websocket)
}

#[test]
fn configured_http_route_connects_to_proxy_and_tunnels_the_exchange_host() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    let peer = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let proxy = peer.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = peer.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(&mut socket);
        for expected in [
            "CONNECT stream.binance.com:443 HTTP/1.1\r\n",
            "Host: stream.binance.com:443\r\n",
            "\r\n",
        ] {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, expected);
        }
        socket.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").unwrap();
    });
    let socket = connect_via("stream.binance.com", 443, Duration::from_secs(3), Some(&proxy)).unwrap();
    assert_eq!(socket.peer_addr().unwrap().to_string(), proxy);
    server.join().unwrap();
}

#[test]
fn public_ws_upgrade_total_deadline_even_with_slow_drip() {
    use std::net::TcpListener;
    let peer = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = peer.local_addr().unwrap();
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = peer.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut request = [0u8; 1024];
        let _ = socket.read(&mut request);
        for byte in b"HTTP/1.1 101 Switching Protocols\r\n" {
            if socket.write_all(&[*byte]).is_err() { break; }
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    let url = format!("ws://{addr}/test");
    let uri = url.parse().unwrap();
    let start = Instant::now();
    let result = websocket_via(&url, &uri, Duration::from_millis(180), false, None);
    let elapsed = start.elapsed();
    assert!(result.is_err());
    assert!(elapsed < Duration::from_millis(800), "absolute deadline: {elapsed:?}");
    thread.join().unwrap();
}

#[test]
fn public_ws_direct_success_retires_handshake_deadline() {
    let peer = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = peer.local_addr().unwrap();
    let thread = std::thread::spawn(move || {
        let (socket, _) = peer.accept().unwrap();
        let mut ws = tungstenite::accept(socket).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        ws.send(tungstenite::Message::Text("ready".into())).unwrap();
    });
    let url = format!("ws://{addr}/test");
    let uri = url.parse().unwrap();
    let mut ws = websocket_via(&url, &uri, Duration::from_secs(2), false, None).unwrap();
    match ws.get_mut() {
        tungstenite::stream::MaybeTlsStream::Plain(s) => {
            assert!(s.deadline.is_none());
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        }
        _ => panic!("unexpected TLS stream"),
    }
    assert_eq!(ws.read().unwrap().into_text().unwrap().as_str(), "ready");
    thread.join().unwrap();
}

// ---------------------------------------------------------------------------
// Bounded DNS pool evidence (loopback/controlled only; no real DNS traffic)
// ---------------------------------------------------------------------------

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        assert!(Instant::now() < deadline, "bounded resolver condition not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn bounded_dns_pool_caps_outstanding_lookups_and_fails_closed() {
    use std::sync::Condvar;
    let pool = ResolverPool::new(2);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mut held = Vec::new();
    for _ in 0..2 {
        let pool = Arc::clone(&pool);
        let gate = Arc::clone(&gate);
        held.push(std::thread::spawn(move || {
            resolve_with(&pool, Instant::now() + Duration::from_secs(5), move || {
                let (lock, wake) = &*gate;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = wake.wait(open).unwrap();
                }
                Ok(vec![SocketAddr::from(([127, 0, 0, 1], 9))])
            })
        }));
    }
    wait_until(|| pool.snapshot().outstanding == 2);
    // The third lookup fails closed immediately: no waiting, no third OS thread.
    let start = Instant::now();
    let error = resolve_with(&pool, Instant::now() + Duration::from_secs(5), || {
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], 9))])
    })
    .expect_err("pool must be exhausted");
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "error: {error}");
    assert!(start.elapsed() < Duration::from_millis(250), "fail-closed wait: {:?}", start.elapsed());
    let snapshot = pool.snapshot();
    assert_eq!(snapshot.capacity, 2);
    assert_eq!(snapshot.peak_outstanding, 2, "peak must stay at the cap: {snapshot:?}");
    assert_eq!(snapshot.pool_exhausted, 1);
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    for worker in held {
        worker.join().unwrap().unwrap();
    }
    wait_until(|| pool.snapshot().outstanding == 0);
    // A released slot is reusable once the OS lookup returns.
    let addrs = resolve_with(&pool, Instant::now() + Duration::from_secs(1), || {
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], 9))])
    })
    .unwrap();
    assert_eq!(addrs, vec![SocketAddr::from(([127, 0, 0, 1], 9))]);
}

#[test]
fn late_dns_answer_after_deadline_is_dropped_and_never_used() {
    let pool = ResolverPool::new(2);
    let start = Instant::now();
    let error = resolve_with(&pool, start + Duration::from_millis(100), || {
        std::thread::sleep(Duration::from_millis(350));
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], 443))])
    })
    .expect_err("deadline must beat the late DNS answer");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_millis(300), "deadline wait: {:?}", start.elapsed());
    // The late answer is dropped when the detached worker answers; its slot returns.
    wait_until(|| pool.snapshot().late_answers == 1 && pool.snapshot().outstanding == 0);
    let snapshot = pool.snapshot();
    assert_eq!(snapshot.deadline_timeouts, 1);
    assert_eq!(snapshot.lookups, 1);
}

#[test]
fn bounded_resolver_propagates_lookup_failure_without_retaining_a_slot() {
    let pool = ResolverPool::new(1);
    let expected = SocketAddr::from(([127, 0, 0, 1], 1234));
    assert_eq!(
        resolve_with(&pool, Instant::now() + Duration::from_secs(1), move || Ok(vec![expected]))
            .unwrap(),
        vec![expected]
    );
    let error = resolve_with(&pool, Instant::now() + Duration::from_secs(1), || Ok(Vec::new()))
        .expect_err("an empty answer is a failed lookup");
    assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
    let error = resolve_with(&pool, Instant::now() + Duration::from_secs(1), || {
        Err(io::Error::other("controlled resolver failure"))
    })
    .expect_err("lookup errors propagate");
    assert_eq!(error.to_string(), "controlled resolver failure");
    wait_until(|| pool.snapshot().outstanding == 0);
    // Already-expired deadlines never spawn an OS lookup at all.
    let before = pool.snapshot().lookups;
    let error = resolve_with(&pool, Instant::now(), move || Ok(vec![expected]))
        .expect_err("expired deadline");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(pool.snapshot().lookups, before);
    assert_eq!(pool.snapshot().deadline_timeouts, 1);
}

#[test]
fn global_bounded_resolver_resolves_loopback_route_within_absolute_deadline() {
    let addrs = resolve_route("127.0.0.1:9", Instant::now() + Duration::from_secs(2))
        .expect("loopback literal route resolves without external traffic");
    assert!(!addrs.is_empty());
    assert!(addrs.iter().all(|addr| addr.ip().is_loopback()));
}

#[test]
fn connect_absolute_deadline_includes_bounded_address_lookup() {
    use std::net::TcpListener;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    // A resolver answering after the absolute end cannot extend the budget or
    // start a late connection: the current attempt fails closed.
    let start = Instant::now();
    let result = connect_via_resolved(
        "controlled.invalid",
        addr.port(),
        start + Duration::from_millis(120),
        None,
        move |_route, _end| {
            std::thread::sleep(Duration::from_millis(150));
            Ok(vec![addr])
        },
    );
    assert!(result.is_err(), "late resolver answer must not produce a connection");
    assert!(start.elapsed() < Duration::from_millis(800), "late connect: {:?}", start.elapsed());
    // Lookup time counts against the same absolute end; a lookup inside the
    // budget still connects within it.
    let start = Instant::now();
    let socket = connect_via_resolved(
        "controlled.invalid",
        addr.port(),
        start + Duration::from_secs(2),
        None,
        move |_route, _end| {
            std::thread::sleep(Duration::from_millis(40));
            Ok(vec![addr])
        },
    )
    .expect("lookup within the absolute budget connects");
    assert!(start.elapsed() >= Duration::from_millis(40));
    drop(socket);
}
