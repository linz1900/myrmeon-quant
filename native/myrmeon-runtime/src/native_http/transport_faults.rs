//! No venue secrets. Each case has one listener and a single accepted socket.
use super::*;

fn fixture() -> (Http, TcpListener, Arc<ServerConfig>) {
    let (tls, server) = config();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = Http {
        target: Target::Controlled(listener.local_addr().unwrap()),
        tls,
        timeout: Duration::from_secs(4),
        standby: std::sync::OnceLock::from(None),
        read_slot: std::sync::OnceLock::from(None),
        write_slot: std::sync::OnceLock::from(Some(ReadSlot::default())),
        runtime: tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    };
    (http, listener, server)
}
fn peer(
    listener: &TcpListener,
    server: Arc<ServerConfig>,
) -> StreamOwned<ServerConnection, TcpStream> {
    let (mut socket, addr) = listener.accept().unwrap();
    assert!(addr.ip().is_loopback());
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut tls = ServerConnection::new(server).unwrap();
    while tls.is_handshaking() {
        tls.complete_io(&mut socket).unwrap();
    }
    StreamOwned::new(tls, socket)
}
fn request(stream: &mut StreamOwned<ServerConnection, TcpStream>, method: &str) {
    request_at(stream, method, "/api/v3/order");
}
fn request_at(stream: &mut StreamOwned<ServerConnection, TcpStream>, method: &str, path: &str) {
    let mut input = BufReader::new(stream);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    assert!(line.starts_with(&format!("{method} {path}?fixture=1 ")));
    loop {
        line.clear();
        assert!(input.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
    }
    assert!(input.buffer().is_empty());
}
fn no_reconnect(listener: &TcpListener) {
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}
fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn pooled_placement_never_replays_after_missing_or_ambiguous_receipt() {
    for list in [false, true] {
        let path = if list {
            "/api/v3/orderList/oco"
        } else {
            "/api/v3/order"
        };
        for body in [
            String::new(),
            ok(r#"{"id":1,"id":2}"#),
            ok("{}") + "trailing",
            "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: keep-alive\r\n\r\n{}".into(),
        ] {
            let (http, listener, server) = fixture();
            thread::scope(|scope| {
                let join = scope.spawn(|| {
                    let mut stream = peer(&listener, server);
                    request_at(&mut stream, "POST", path);
                    stream.write_all(body.as_bytes()).unwrap();
                    stream.flush().unwrap();
                });
                let pending = http
                    .send(
                        http.connect_order().unwrap(),
                        Method::POST,
                        path,
                        "fixture=1",
                        "test",
                        Some(&mut |f| f()),
                    )
                    .unwrap();
                let reply = if list {
                    pending.read()
                } else {
                    pending.read_binance_order()
                };
                assert!(reply.is_err());
                join.join().unwrap();
            });
            assert!(http.writes().unwrap().lock().unwrap().is_none());
            no_reconnect(&listener);
        }
    }
}

#[test]
fn consumed_placement_timeout_is_neither_replayed_nor_pooled() {
    let (mut http, listener, server) = fixture();
    thread::scope(|scope| {
        let (seen, wait) = std::sync::mpsc::channel();
        let local = &listener;
        let join = scope.spawn(move || {
            let mut stream = peer(local, server);
            request(&mut stream, "POST");
            seen.send(()).unwrap();
            // Keep the connection open without a reply until the client
            // times out. Any second application request is a failure.
            assert!(!matches!(stream.read(&mut [0; 1]), Ok(1)));
        });
        let session = http.connect_order().unwrap();
        http.timeout = Duration::from_millis(250);
        let pending = http
            .send(
                session,
                Method::POST,
                "/api/v3/order",
                "fixture=1",
                "test",
                Some(&mut |f| f()),
            )
            .unwrap();
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        let error = pending.read_binance_order().err().unwrap();
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ),
            "{error}"
        );
        join.join().unwrap();
    });
    assert!(http.writes().unwrap().lock().unwrap().is_none());
    no_reconnect(&listener);
}

#[test]
fn revoked_after_one_ciphertext_byte_never_completes_or_replays() {
    let (http, listener, server) = fixture();
    thread::scope(|scope| {
        let (ready, wait) = std::sync::mpsc::channel();
        let local = &listener;
        let join = scope.spawn(move || {
            let mut stream = peer(local, server);
            ready.send(()).unwrap();
            let mut prefix = [0; 4];
            assert_eq!(stream.sock.read(&mut prefix).unwrap(), 1);
            assert_eq!(prefix[0], 23);
            assert!(!matches!(stream.sock.read(&mut prefix), Ok(1..)));
        });
        let mut bytes = 0;
        let session = http.connect_order().unwrap();
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        let sent = http.send(
            session,
            Method::POST,
            "/api/v3/order",
            "fixture=1",
            "test",
            Some(&mut |f| {
                if bytes != 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                let written = f()?;
                bytes += written;
                Ok(written)
            }),
        );
        assert_eq!(sent.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(bytes, 1);
        join.join().unwrap();
    });
    no_reconnect(&listener);
}

#[test]
fn checked_out_socket_with_late_bytes_or_expiry_cannot_start_a_write() {
    for expired in [false, true] {
        let (http, listener, server) = fixture();
        thread::scope(|scope| {
            let (notify, rx) = std::sync::mpsc::channel();
            let local = &listener;
            let join = scope.spawn(move || {
                let mut stream = peer(local, server);
                request(&mut stream, "POST");
                stream.write_all(ok("{}").as_bytes()).unwrap();
                stream.flush().unwrap();
                rx.recv().unwrap();
                if !expired {
                    stream.write_all(ok(r#"{"id":1}"#).as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
                assert!(!matches!(stream.read(&mut [0; 1]), Ok(1)));
            });
            http.send(
                http.connect_order().unwrap(),
                Method::POST,
                "/api/v3/order",
                "fixture=1",
                "test",
                Some(&mut |f| f()),
            )
            .unwrap()
            .read_binance_order()
            .unwrap();
            let mut checked = http.connect_order().unwrap();
            assert_eq!(take_preparation().path, "REUSED");
            notify.send(()).unwrap();
            if expired {
                checked.born = Instant::now() - Duration::from_secs(30);
            } else {
                assert_eq!(checked.socket.stream.peek(&mut [0; 1]).unwrap(), 1);
            }
            let mut bytes = 0;
            let sent = http.send(
                checked,
                Method::POST,
                "/api/v3/order",
                "fixture=2",
                "test",
                Some(&mut |write| {
                    let n = write()?;
                    bytes += n;
                    Ok(n)
                }),
            );
            assert!(sent.is_err());
            assert_eq!(bytes, 0);
            join.join().unwrap();
        });
        no_reconnect(&listener);
    }
}

#[test]
fn standby_checkout_cannot_send_after_unexpected_response() {
    let (http, listener, mut server) = fixture();
    // The first byte observed by the client must belong to the injected reply.
    Arc::make_mut(&mut server).send_tls13_tickets = 0;
    thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        let local = &listener;
        let join = scope.spawn(move || {
            let mut stream = peer(local, server);
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
            stream.write_all(ok("{}").as_bytes()).unwrap();
            stream.flush().unwrap();
            assert!(!matches!(stream.read(&mut [0; 1]), Ok(1)));
        });
        let unused = http.connect().unwrap();
        let checked = unused.checkout(http.timeout).unwrap();
        assert_eq!(checked.requests, 0);
        tx.send(()).unwrap();
        assert_eq!(checked.socket.stream.peek(&mut [0; 1]).unwrap(), 1);
        let mut written = 0;
        let sent = http.send(
            checked,
            Method::POST,
            "/api/v3/order",
            "fixture=1",
            "test",
            Some(&mut |send| {
                let n = send()?;
                written += n;
                Ok(n)
            }),
        );
        assert!(sent.is_err());
        assert_eq!(written, 0);
        join.join().unwrap();
    });
    no_reconnect(&listener);
}

#[test]
fn cancellation_never_populates_the_placement_slot() {
    let (http, listener, server) = fixture();
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut stream = peer(&listener, server);
            request(&mut stream, "DELETE");
            stream.write_all(ok("{}").as_bytes()).unwrap();
            stream.flush().unwrap();
            assert!(!matches!(stream.read(&mut [0; 1]), Ok(1)));
        });
        http.send(
            http.connect().unwrap(),
            Method::DELETE,
            "/api/v3/order",
            "fixture=1",
            "test",
            Some(&mut |w| w()),
        )
        .unwrap()
        .read()
        .unwrap();
    });
    assert!(http.writes().unwrap().lock().unwrap().is_none());
    no_reconnect(&listener);
}

#[test]
fn standby_deadline_uses_all_placements_and_does_not_repeat() {
    let (refill, rx) = std::sync::mpsc::sync_channel(1);
    let worker = Standby {
        eager: true,
        refill,
        ready: Default::default(),
        last_order: Default::default(),
    };
    let start = Instant::now();
    assert_eq!(worker.next_setup(start), start);
    let slow = start + Duration::from_secs(60);
    let due = worker.next_setup(slow);
    assert_eq!(due, slow + Duration::from_secs(55));
    assert!(worker.take(Duration::from_secs(1), due).is_none());
    assert_eq!(rx.try_recv().unwrap(), due);
    let burst = slow + Duration::from_millis(100);
    assert_eq!(worker.next_setup(burst), burst);
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_tls_tickets_after_checkout_are_distinct_from_unsolicited_application_data() {
    check_late_ticket(false);
}

#[test]
fn incomplete_late_ticket_blocks_first_write() {
    check_late_ticket(true);
}

fn check_late_ticket(fragment: bool) {
    let (http, listener, server) = fixture();
    assert!(server.send_tls13_tickets > 0);
    let (release, wait) = std::sync::mpsc::channel();
    let (sent, length) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let local = &listener;
        let join = scope.spawn(move || {
            let (mut tcp, addr) = local.accept().unwrap();
            assert!(addr.ip().is_loopback());
            tcp.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut tls = ServerConnection::new(server).unwrap();
            while !tls.wants_write() {
                assert!(tls.read_tls(&mut tcp).unwrap() > 0);
                tls.process_new_packets().unwrap();
            }
            while tls.wants_write() {
                tls.write_tls(&mut tcp).unwrap();
            }
            // The client can finish locally. Withhold its Finished from
            // server processing until the unused session has checked out.
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            while tls.is_handshaking() {
                assert!(tls.read_tls(&mut tcp).unwrap() > 0);
                tls.process_new_packets().unwrap();
            }
            assert!(tls.wants_write());
            let mut tickets = Vec::new();
            while tls.wants_write() {
                tls.write_tls(&mut tickets).unwrap();
            }
            assert!(tickets.len() > 5);
            if fragment {
                tickets.truncate(5);
            }
            tcp.write_all(&tickets).unwrap();
            sent.send(tickets.len()).unwrap();
            let mut wire = StreamOwned::new(tls, tcp);
            if fragment {
                assert!(!matches!(wire.read(&mut [0; 1]), Ok(1)));
                return;
            }
            request(&mut wire, "POST");
            wire.write_all(ok(r#"{"id":1}"#).as_bytes()).unwrap();
            wire.flush().unwrap();
        });
        let used = http.connect().unwrap().checkout(http.timeout).unwrap();
        release.send(()).unwrap();
        let mut buf = vec![0; length.recv_timeout(Duration::from_secs(3)).unwrap()];
        let until = Instant::now() + Duration::from_secs(3);
        while used.socket.stream.peek(&mut buf).unwrap() < buf.len() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        let mut written = 0;
        let result = http.send(
            used,
            Method::POST,
            "/api/v3/order",
            "fixture=1",
            "test",
            Some(&mut |w| {
                let n = w()?;
                written += n;
                Ok(n)
            }),
        );
        if fragment {
            assert!(result.is_err());
            assert_eq!(written, 0);
        } else {
            let reply = result.unwrap().read_binance_order().unwrap();
            assert_eq!(reply.body.int_field("id"), Ok(1));
        }
        join.join().unwrap();
    });
    no_reconnect(&listener);
}
