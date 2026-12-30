//! Opt-in, loopback-only timing probe. The controlled peer never receives
//! a credential, an account, a signature or any economic instruction.
use super::*;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::thread;

#[path = "transport_faults.rs"]
mod faults;

fn config() -> (Arc<ClientConfig>, Arc<ServerConfig>) {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
        ))
        .unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.enable_early_data = false;
    client.resumption = rustls::client::Resumption::disabled();
    let cert =
        CertificateDer::from_pem_slice(include_bytes!("../../tests/binance_fixture/localhost.pem"))
            .unwrap();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!(
        "../../tests/binance_fixture/localhost-test-key.pem"
    ))
    .unwrap();
    let server = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    (Arc::new(client), Arc::new(server))
}

#[derive(Default)]
struct Peer {
    accepted: usize,
    handshake: usize,
    used: BTreeSet<usize>,
    posts: BTreeSet<usize>,
    gets: BTreeSet<usize>,
    duplicates: usize,
}

fn respond(
    mut tcp: TcpStream,
    config: Arc<ServerConfig>,
    rtt: Duration,
    id: usize,
    peer: Arc<Mutex<Peer>>,
) -> io::Result<()> {
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(Duration::from_secs(85)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut session = ServerConnection::new(config).map_err(io::Error::other)?;
    // Model one RTT for TCP setup and one for the full TLS 1.3 exchange.
    // The wait is before the server flight, so it applies to standby too.
    thread::sleep(rtt * 2);
    while session.is_handshaking() {
        session.complete_io(&mut tcp)?;
    }
    assert_eq!(
        session.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );
    peer.lock().unwrap().handshake += 1;
    let mut input = BufReader::new(StreamOwned::new(session, tcp));
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut fields = line.split_whitespace();
        let method = fields.next().unwrap();
        let uri = fields.next().unwrap();
        let (path, num) = uri.split_once("?fixture=").unwrap();
        let order = num.parse::<usize>().unwrap();
        assert!(matches!(
            (method, path),
            ("GET", "/balance-allowance") | ("POST", "/order" | "/api/v3/order" | "/fapi/v1/order")
        ));
        let mut keep = false;
        loop {
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if line == "\r\n" {
                break;
            }
            keep |= line.trim().eq_ignore_ascii_case("connection: keep-alive");
        }
        {
            let mut seen = peer.lock().unwrap();
            seen.used.insert(id);
            let unique = if method == "GET" {
                seen.gets.insert(order)
            } else {
                seen.posts.insert(order)
            };
            if !unique {
                seen.duplicates += 1;
            }
        }
        thread::sleep(rtt);
        let body = format!("{{\"fixture\":{order},\"socket\":{id}}}");
        let wire = input.get_mut();
        write!(wire,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: {}\r\n\r\n{}",body.len(),if keep {"keep-alive"} else {"close"},body)?;
        wire.flush()?;
        if !keep {
            return Ok(());
        }
    }
}

fn attempt(client: Arc<Http>, route: &'static str, id: usize, planned: Instant) -> String {
    let start = Instant::now();
    let mut first = None;
    let mut sent = false;
    let mut path = "NONE";
    let mut connect = -1;
    let result = (|| -> io::Result<i64> {
        if route == "/order" {
            client.overlap_order_handshake();
            let read = client.connect_read()?;
            let r = client
                .send_application(
                    read,
                    Method::GET,
                    &format!("/balance-allowance?fixture={id}"),
                    &[],
                    &[],
                    None,
                )?
                .read()?;
            if r.status != 200 || r.body.int_field("fixture") != Ok(id as i64) {
                return Err(invalid("wrong preflight"));
            }
        }
        let session = client.connect_order()?;
        let prep = take_preparation();
        path = prep.path;
        connect = prep.connect_ns;
        let mut gate = |write: &mut dyn FnMut() -> io::Result<usize>| {
            let n = write()?;
            if n > 0 && first.is_none() {
                first = Some(start.elapsed().as_micros())
            }
            Ok(n)
        };
        let pending = client.send_application(
            session,
            Method::POST,
            &format!("{route}?fixture={id}"),
            &[],
            &[],
            Some(&mut gate),
        )?;
        sent = true;
        let reply = if route == "/order" {
            pending.read_placement()?
        } else {
            pending.read_binance_order()?
        };
        if reply.status != 200
            || reply.body.int_field("fixture") != Ok(id as i64)
            || reply.reused != (path == "REUSED")
        {
            return Err(invalid("wrong receipt"));
        }
        reply.body.int_field("socket").map_err(io::Error::other)
    })();
    let ack = start.elapsed().as_micros();
    let failure = result
        .as_ref()
        .err()
        .map(|e| format!("{:?}", e.kind()))
        .unwrap_or_else(|| "OK".into());
    format!(
        "{id},{path},{connect},{},{ack},{},{},{},{failure}",
        first.map(|n| n as i64).unwrap_or(-1),
        start.saturating_duration_since(planned).as_micros(),
        u8::from(sent),
        result.unwrap_or(-1)
    )
}

fn cell(
    route: &'static str,
    delay: u64,
    interval: u64,
    replicas: usize,
    repeats: usize,
    phase: u64,
) {
    let (tls, server) = config();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = Target::Controlled(listener.local_addr().unwrap());
    let quit = Arc::new(AtomicBool::new(false));
    let done = quit.clone();
    let seen = Arc::new(Mutex::new(Peer::default()));
    let peer = seen.clone();
    let accept = thread::spawn(move || {
        let mut handlers = Vec::new();
        for incoming in listener.incoming() {
            let tcp = incoming.unwrap();
            if done.load(Ordering::Acquire) {
                break;
            }
            assert!(tcp.peer_addr().unwrap().ip().is_loopback());
            let id = {
                let mut p = peer.lock().unwrap();
                p.accepted += 1;
                p.accepted
            };
            let (config, counts) = (server.clone(), peer.clone());
            handlers.push(thread::spawn(move || {
                let _ = respond(tcp, config, Duration::from_millis(delay), id, counts);
            }));
        }
        for h in handlers {
            h.join().unwrap();
        }
    });
    let mut clients = Vec::new();
    let base = Instant::now() + Duration::from_millis(phase);
    // Cold entry and subsequent requests use identical schedules across modes.
    // Stagger independent clients instead of delaying a request behind its ACK.
    for rep in 0..replicas {
        let when = base + Duration::from_millis(rep as u64 * interval.min(12000) / replicas as u64);
        let tls = tls.clone();
        clients.push(thread::spawn(move || {
            thread::sleep(when.saturating_duration_since(Instant::now()));
            let http = Arc::new(Http {
                target,
                tls: tls.clone(),
                timeout: Duration::from_secs(6),
                standby: Default::default(),
                read_slot: Default::default(),
                write_slot: Default::default(),
                runtime: tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .unwrap(),
            });
            http.standby.get_or_init(|| Standby::start(&http));
            let start = Instant::now() + Duration::from_millis(1200);
            let mut writers = Vec::new();
            for i in 0..=repeats {
                let when = start + Duration::from_millis(interval * i as u64);
                thread::sleep(when.saturating_duration_since(Instant::now()));
                let client = http.clone();
                writers.push(thread::spawn(move || {
                    let row = attempt(client, route, rep * 10000 + i, when);
                    println!("RTT_ROW,{delay},{interval},{rep},{i},{row}");
                }));
            }
            for w in writers {
                w.join().unwrap();
            }
        }));
    }
    for client in clients {
        client.join().unwrap();
    }
    thread::sleep(Duration::from_millis(2 * delay + 300));
    quit.store(true, Ordering::Release);
    if let Target::Controlled(addr) = target {
        drop(TcpStream::connect(addr).unwrap());
    }
    accept.join().unwrap();
    let p = seen.lock().unwrap();
    println!(
        "RTT_END,{delay},{interval},{},{},{},{},{},{}",
        p.accepted,
        p.handshake,
        p.used.len(),
        p.posts.len(),
        p.gets.len(),
        p.duplicates
    );
}

#[test]
#[ignore = "isolated local TLS latency matrix, run through transport_matrix.py"]
fn controlled_transport_rtt() {
    let route = match std::env::var("MYRMEON_RTT_FIXTURE").unwrap().as_str() {
        "spot" => "/api/v3/order",
        "usdm" => "/fapi/v1/order",
        "clob" => "/order",
        _ => panic!("fixture"),
    };
    if std::env::var_os("MYRMEON_RTT_SMOKE").is_some() {
        return cell(route, 20, 100, 1, 4, 0);
    }
    let mut cases = Vec::new();
    for (i, delay) in [20, 100, 300].into_iter().enumerate() {
        for (gap, n, m, shift) in [
            (60000, 25, 4, 0),
            (5000, 4, 25, 17500),
            (100, 1, 120, 26000),
        ] {
            cases.push(thread::spawn(move || {
                cell(
                    route,
                    delay,
                    gap,
                    n,
                    m,
                    shift + i as u64 * 297 + if gap == 100 { i as u64 * 15000 } else { 0 },
                )
            }));
        }
    }
    for case in cases {
        case.join().unwrap();
    }
}
