//! Independent restart uses its own fresh cluster and an operational config.
//! Never run concurrently with another case in this disposable cluster.
use super::*;

#[path = "sale_cuts.rs"]
mod cuts;
const CASE: &str = "rc4_pg_independent_sale";

fn serve_startup(listener: &TcpListener, tls: &Arc<ServerConfig>, books: &Books) {
    let expected: BTreeSet<_> = books
        .bids
        .iter()
        .map(|b| b.client_order_id.as_str().to_owned())
        .collect();
    let mut queried = BTreeSet::new();
    let mut wallet = false;
    loop {
        let (wire, route, mut params) = signed_get(listener, tls, accept(listener), KEY);
        match route.as_str() {
            "/api/v3/order" => {
                assert_eq!(params.remove("symbol").as_deref(), Some("BTCUSDT"));
                let client = params.remove("origClientOrderId").unwrap();
                assert!(expected.contains(&client) && params.is_empty());
                queried.insert(client);
                reply(wire, Json::object());
            }
            "/api/v3/account" => {
                assert!(!wallet && params.is_empty());
                wallet = true;
                let data = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
                reply(wire, data.wallet.set("canTrade", Json::Bool(true)));
            }
            "/api/v3/openOrders" => {
                assert!(wallet && params.is_empty());
                let data = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
                reply(wire, Json::array(data.orders));
                serve_arrays(
                    listener,
                    &books.peer,
                    books.purchase_ms,
                    books.bids_ms,
                    Variant::Consistent,
                );
                sale_peer::serve_fees(listener, tls);
                break;
            }
            _ => panic!("unexpected startup route {route}"),
        }
    }
    assert_eq!(queried, expected);
}

fn child(lane: &Path) -> ! {
    let (finish, signal) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        use std::io::Read;
        let mut byte = [0];
        if std::io::stdin().read_exact(&mut byte).is_err() || byte != [1] {
            std::process::exit(71);
        }
        finish.send(()).unwrap();
    });
    // Stop in the owner callback after publishing the final durable proof.
    // The parent checks that proof before acknowledging through the private pipe.
    let finish_owner = move || -> ! {
        signal.recv_timeout(Duration::from_secs(15)).unwrap();
        std::process::exit(0)
    };
    let cfg = ServiceConfig::load(&lane.join("service.json")).unwrap();
    assert!(
        cfg.capital_fixture.is_some()
            && cfg.mode == Mode::LiveControlled
            && cfg.account == "synthetic"
    );
    let lane = lane.to_owned();
    let boundary = cuts::Boundary::install(&lane);
    let initial = std::cell::OnceCell::new();
    let marker = lane.join("owner.json");
    let worker = lane.join("worker-ready.json");
    let started = std::cell::Cell::new(false);
    crate::service::rv5_paused_fills::OBSERVER.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |rt| {
            if !marker.exists() {
                initial.set(cuts::historical(rt.core())).unwrap();
                let head = rt.journal.durable_digest();
                assert!(rt.stopped && rt.gateway.is_stopped() && !rt.economic_restore_complete);
                assert!(rt.spot_history_pin.is_some() && rt.capital_owner.is_some());
                assert_eq!(rt.core().last_event_id(), Some(head));
                let facts = Json::object()
                    .set("head", Json::str(head.hex()))
                    .set("generation", Json::int(rt.core().auth_generation() as i64))
                    .set("obligations", obligations(rt.core()))
                    .set("reason", Json::str(&rt.restore.reason));
                jsonutil::save_durable(&marker, &facts).unwrap();
            }
            if lane.join("consent.json").is_file() && !started.get() {
                let program = c_worker::strategy(rt.config.order_deadline_ns);
                capital::cold_sale::begin(rt, program).unwrap();
                started.set(true);
            }
            if started.get() && !worker.exists() {
                if let Some((sid, pid)) = capital::cold_sale::ready(rt).unwrap() {
                    let proof = Json::object()
                        .set("session", Json::int(sid as i64))
                        .set("pid", Json::int(pid as i64));
                    jsonutil::save_durable(&worker, &proof).unwrap();
                }
            }
            let durable = lane.join("reservation.json");
            if worker.exists() && !durable.exists() {
                if let Some(row) = capital::cold_sale::durable(rt).unwrap() {
                    assert!(rt.stopped && rt.gateway.is_stopped());
                    jsonutil::save_durable(&durable, &row).unwrap();
                }
            }
            if durable.exists() {
                assert_eq!(initial.get().unwrap(), &cuts::historical(rt.core()));
                if let Some(boundary) = &boundary {
                    boundary.check(rt);
                    if lane.join("denied.json").is_file() {
                        finish_owner();
                    }
                    return;
                }
            }
            let sent = lane.join("peer-confirmed.json");
            if durable.exists() && !sent.exists() && rt.journal.durable_prefix() == rt.core().seq()
            {
                if let Some((_, sale)) = rt
                    .core()
                    .orders()
                    .find(|(_, o)| o.venue_order_id.as_deref() == Some("704"))
                {
                    assert_eq!(sale.auth_generation, 2);
                    assert_eq!(sale.strategy.as_str(), "C");
                    assert!(sale.writer_started && sale.handed_off);
                    assert!(
                        rt.stopped
                            && rt.gateway.is_stopped()
                            && rt.core().capital_domain_uncertain()
                    );
                    assert_eq!(rt.gateway.sent_count(), 1);
                    assert_eq!(rt.gateway.send_started_count(), 1);
                    assert_eq!(rt.core().orders().count(), 4);
                    assert_eq!(
                        rt.core()
                            .ledger()
                            .allocated_reserved(&AssetId::new("USDT").unwrap())
                            .unwrap(),
                        cash("20.02")
                    );
                    assert_eq!(
                        rt.core()
                            .ledger()
                            .allocated_reserved(&AssetId::new("ETH").unwrap())
                            .unwrap(),
                        cash("0.1")
                    );
                    let current = Json::object()
                        .set("client", Json::str(sale.client_order_id.as_str()))
                        .set("seq", Json::int(rt.core().seq() as i64))
                        .set("head", Json::str(rt.journal.durable_digest().hex()));
                    jsonutil::save_durable(&sent, &current).unwrap();
                    finish_owner();
                }
            }
        }));
    });
    crate::service::run_lane(cfg, Vec::new(), None, None).unwrap();
    panic!("unexpected owner exit")
}

fn spawn(lane: &Path) -> Owner {
    let exe = lane.join("test-owner.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let worker = PathBuf::from(std::env::var_os("MYRMEON_RC4_WORKER").unwrap());
    assert!(worker.is_absolute() && worker.file_name().unwrap() == "myrmeon-strategy-worker.exe");
    std::fs::copy(worker, lane.join("myrmeon-strategy-worker.exe")).unwrap();
    let mut cmd = Command::new(exe);
    cmd.args(["--ignored", "--nocapture", "--test-threads=1", CASE])
        .env(OWNER, "1")
        .stdin(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Owner(cmd.spawn().unwrap())
}

fn finish_verified_owner(owner: &mut Owner) {
    use std::io::Write;
    assert!(owner.0.try_wait().unwrap().is_none());
    owner.0.stdin.take().unwrap().write_all(&[1]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = owner.0.try_wait().unwrap() {
            assert!(status.success(), "unexpected sale owner exit {status}");
            return;
        }
        assert!(Instant::now() < deadline, "sale owner failed to exit");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait(owner: &mut Owner, path: &Path) -> Json {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(row) = jsonutil::load(path) {
            return row;
        }
        assert!(
            owner.0.try_wait().unwrap().is_none(),
            "owner exited before {path:?}"
        );
        thread::sleep(Duration::from_millis(4));
    }
    for entry in std::fs::read_dir(path.parent().unwrap()).unwrap().flatten() {
        let file = entry.path();
        eprintln!("artifact {:?}", file.file_name());
        if file.extension().is_some_and(|x| x == "log") {
            if let Ok(s) = std::fs::read_to_string(&file) {
                for line in s.lines().rev().take(3) {
                    eprintln!("{}", line.chars().take(250).collect::<String>());
                }
            }
        }
    }
    let workers = path.parent().unwrap().join("status.capital-workers");
    if let Ok(dirs) = std::fs::read_dir(workers) {
        for dir in dirs.flatten() {
            for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
                let name = entry.file_name();
                if !name.to_string_lossy().contains("log") {
                    continue;
                }
                if let Ok(log) = std::fs::read_to_string(entry.path()) {
                    for line in log.lines().rev().take(4) {
                        eprintln!("Worker {}", line.chars().take(200).collect::<String>());
                    }
                }
            }
        }
    }
    panic!("timeout waiting for {path:?}");
}

#[test]
#[ignore = "disposable PostgreSQL and native loopback only"]
fn rc4_pg_independent_sale() {
    let (lane, pg) = disposable_lane();
    if std::env::var(OWNER).as_deref() == Ok("1") {
        child(&lane);
    }
    std::fs::create_dir(&lane).unwrap();
    let config = journal_config(&lane, pg.clone()).set("rolling_prefix", Json::Bool(true));
    jsonutil::save(&lane.join("journal.json"), &config).unwrap();
    let (_journal, mut socket) = connect(&lane);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let journal = jsonutil::load(&lane.join("journal-ready.json"))
        .unwrap()
        .set("pg", pg);
    let cfg = sale_config::prepare(&lane, &journal, listener.local_addr().unwrap());
    let mut books = Books::unresolved();
    let rt = &mut books.sim.rt;
    rt.config.account_origin = cfg.account_origin;
    rt.config.status_file = cfg.status_file.clone();
    rt.config.stop_file = cfg.stop_file.clone();
    // Have the original owner publish its scoped STOP set. A restart must
    // never interpret a missing snapshot as a clean management history.
    load_strategy_stops(rt, false).unwrap();
    assert!(!rt.scoped_stops.invalid && rt.stopped_strategies.is_empty());
    jsonutil::save_durable(&lane.join("status.epoch"), &cfg.epoch_record(1)).unwrap();
    let stream = rt.journal.stream_id().to_owned();
    let epoch = DurableEpoch {
        epoch: 1,
        durable_prefix: rt.journal.durable_prefix(),
        durable_digest: rt.journal.durable_digest(),
        events: books.sim.recorded_appends.take().unwrap(),
    };
    let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
        .set("stream_id", Json::str(&stream))
        .set("last_epoch", Json::int(0))
        .set("durable_prefix", Json::int(0))
        .set("durable_digest", Json::str(Digest::ZERO.hex()));
    write_frame(&mut socket, &genesis).unwrap();
    assert_eq!(
        Pin::from_journal(&stream, &read_frame(&mut socket).unwrap())
            .unwrap()
            .admitted_sequence(),
        0
    );
    let prior = commit(&mut socket, &stream, &epoch, 0);
    native_scan(&mut books, Variant::Consistent).unwrap();
    let mut owner = spawn(&lane);
    let tls = loopback_tls();
    serve_startup(&listener, &tls, &books);
    let facts = wait(&mut owner, &lane.join("owner.json"));
    let ready = wait(&mut owner, &cfg.ready_file);
    assert_eq!(ready.int_field("pid"), Ok(i64::from(owner.0.id())));
    assert_eq!(facts.str_field("head").unwrap(), epoch.durable_digest.hex());
    assert_eq!(
        facts.get("obligations"),
        Some(&obligations(books.sim.rt.core()))
    );
    assert_eq!(facts.int_field("generation"), Ok(1));
    assert_eq!(ready.int_field("restore_epoch"), Ok(2));
    assert_eq!(head(&mut socket, &stream), prior);
    let approval = capital::cold_sale::request(
        &cfg,
        books.sim.rt.core(),
        ready.str_field("writer_instance_id").unwrap(),
        2,
        jsonutil::now_ns() + 20_000_000_000,
    )
    .unwrap();
    jsonutil::save_durable(&lane.join("consent.json"), &approval).unwrap();
    let worker = wait(&mut owner, &lane.join("worker-ready.json"));
    assert_eq!(
        jsonutil::load(&lane.join("consumed.json")).unwrap(),
        approval
    );
    assert!(worker.int_field("pid").unwrap() > 0);
    eprintln!("RC4_COLD_WORKER {}", worker.canonical_string());
    let _reader = sale_reader::send(ready.str_field("bind").unwrap().parse().unwrap(), &cfg);
    serve_counted(&listener, &tls, &books);
    let accepted = wait(&mut owner, &lane.join("reservation.json"));
    assert_eq!(
        accepted.uint_field::<u64>("sequence").unwrap(),
        epoch.durable_prefix + 2
    );
    if let Ok(cut) = std::env::var("MYRMEON_RC4_CUT") {
        cuts::verify(
            &cut,
            &lane,
            &listener,
            &tls,
            &books,
            &mut owner,
            _reader,
            &cfg,
            &mut socket,
            &stream,
        );
        return;
    }
    let client = sale_peer::receive_sale(&listener, &tls);
    assert_eq!(accepted.str_field("client").unwrap(), client);
    let confirmed = wait(&mut owner, &lane.join("peer-confirmed.json"));
    assert_eq!(confirmed.str_field("client").unwrap(), client);
    let recorded = Pin::from_journal(&stream, &head(&mut socket, &stream)).unwrap();
    assert_eq!(
        recorded.anchor.position.sequence,
        confirmed.uint_field::<u64>("seq").unwrap()
    );
    assert_eq!(
        recorded.anchor.position.event_id.hex(),
        confirmed.str_field("head").unwrap()
    );
    eprintln!("RC4_COLD_CONFIRMED {}", confirmed.canonical_string());
    eprintln!("RC4_COLD_RESERVED {}", accepted.canonical_string());
    finish_verified_owner(&mut owner);
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    eprintln!(
        "LIVE_PG RC4 configured owner={} stop={} reason={} prefix={} owner_exit=0",
        owner.0.id(),
        ready.bool_field("stopped").unwrap(),
        facts.str_field("reason").unwrap(),
        epoch.durable_prefix
    );
}

fn serve_counted(listener: &TcpListener, tls: &Arc<ServerConfig>, books: &Books) {
    let mut rows = None;
    for (i, (path, symbol)) in GETS.into_iter().enumerate() {
        let stream = verified_get(listener, tls, path, symbol.map(|s| (s, "0")));
        let responses = rows.get_or_insert_with(|| {
            Cut::Complete.responses(PeerInventory::read(
                &books.peer,
                books.purchase_ms,
                books.bids_ms,
            ))
        });
        reply(stream, responses[i].clone());
    }
    let [wallet, opens, ..] = rows.unwrap();
    let account = verified_get(listener, tls, "/api/v3/account", None);
    let ordinary = Json::object()
        .set("canTrade", Json::Bool(true))
        .set("accountType", Json::str("SPOT"))
        .set("updateTime", wallet.get("updateTime").unwrap().clone())
        .set("balances", wallet.get("balances").unwrap().clone());
    reply(account, ordinary);
    let orders = verified_get(listener, tls, "/api/v3/openOrders", None);
    reply(orders, opens.get("orders").unwrap().clone());
}
