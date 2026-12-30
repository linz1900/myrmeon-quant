//! Interrupt the actual writer after the TLS handshake and its first claim.
//! The peer independently checks that no HTTP application bytes arrive.
use super::*;
use std::io::Read;

pub(super) fn historical(core: &EconomicCore) -> Json {
    let mut original = Json::object();
    let mut owners = BTreeSet::new();
    for (id, row) in core.orders().filter(|(_, o)| o.auth_generation == 1) {
        let name = row.strategy.as_str();
        assert!(owners.insert(name));
        match name {
            "A" | "B" => {
                assert_eq!(row.state.as_str(), "UNKNOWN");
                assert!(row.handed_off && row.venue_order_id.is_none() && row.fills.is_empty());
                assert_eq!(row.reserved_cash, cash("10.01"));
            }
            "C" => {
                assert_eq!(row.state.as_str(), "FILLED");
                assert_eq!(row.venue_order_id.as_deref(), Some("700"));
            }
            _ => panic!("unapproved prior owner"),
        }
        let bound = core.capital().order_owner(id).unwrap();
        original = original.set(
            &id.hex(),
            Json::object()
                .set("owner", bound.to_json())
                .set("client", Json::str(row.client_order_id.as_str()))
                .set(
                    "attempt",
                    Json::str(row.attempt_id.expect("old transport attempt").hex()),
                ),
        );
    }
    assert_eq!(owners, BTreeSet::from(["A", "B", "C"]));
    original
}

fn withdraw(rt: &mut Runtime) {
    let revoke = cmd("REVOKE");
    let revision = rt.core().financial_revision();
    let transfer = cmd("TRANSFER_POSITION")
        .set("allocation_id", Json::str("D"))
        .set("strategy_id", Json::str("D"))
        .set("task_id", Json::str("desktop"))
        .set("instrument", Json::str("ETHUSDT"))
        .set("asset", Json::str("ETH"))
        .set("financial_revision", Json::int(revision as i64))
        .set("sources", Json::array(vec![Json::object()
            .set("source_strategy", Json::str("C"))
            .set("quantity", Json::str("0.06"))]));
    let epoch = rt.gateway.spot_revision();
    let rejected = |result: Result<Option<Json>>, reason: &str| {
        let error = result.unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    };
    rejected(
        capital::cold_sale::owner_command(rt, &transfer, false),
        "CAPITAL_OWNER_NOT_READY",
    );
    rejected(
        capital::simulate_redelivery(rt, &revoke),
        "CAPITAL_CREDENTIAL_OR_PRINCIPAL_MISMATCH",
    );
    for (command, preflight) in [
        (revoke.clone(), true),
        (revoke.clone().set("grant_generation", Json::int(2)), false),
    ] {
        rejected(
            capital::cold_sale::owner_command(rt, &command, preflight),
            "CAPITAL_ECONOMIC_RESTORE_REQUIRED",
        );
    }
    assert_eq!(rt.gateway.spot_revision(), epoch);
    assert!(rt.gateway.stop_records().is_empty());
    rejected(
        capital::cold_sale::owner_command(rt, &revoke, false),
        "CAPITAL_ECONOMIC_RESTORE_REQUIRED",
    );
    assert!(rt.gateway.stop_records().iter().any(|r| r.reason == "CONTROLLED_GRANT_WITHDRAWN"));
    assert_eq!(rt.core().financial_revision(), revision);
    assert_eq!(rt.core().seq(), 26);
    assert!(rt.core().pending_capital_receipt().is_none());
    assert!(!rt.core().capital().confirmed_grant().unwrap().revoked);
    assert!(rt.core().capital().allocation("D").is_none());
}

pub(super) struct Boundary {
    cut: String,
    lane: PathBuf,
    barrier: Arc<BoundaryBarrier>,
    handled: std::cell::Cell<bool>,
}
impl Boundary {
    pub(super) fn install(lane: &Path) -> Option<Self> {
        let cut = std::env::var("MYRMEON_RC4_CUT").ok()?;
        let barrier = BoundaryBarrier::armed();
        capital::cold_sale::BARRIER.with(|slot| slot.set(Some(barrier.clone())));
        Some(Self {
            cut,
            lane: lane.to_owned(),
            barrier,
            handled: std::cell::Cell::new(false),
        })
    }

    pub(super) fn check(&self, rt: &mut Runtime) {
        if self.barrier.entered() != 1 {
            return;
        }
        if !self.handled.get() {
            assert_eq!(rt.gateway.send_started_count(), 0);
            let parked = self.lane.join("parked.json");
            if !parked.exists() {
                jsonutil::save_durable(
                    &parked,
                    &Json::object().set("prefix", Json::int(rt.journal.durable_prefix() as i64)),
                )
                .unwrap();
                return;
            }
            if !self.lane.join("interrupt.json").is_file() {
                return;
            }
            match self.cut.as_str() {
                "stop" => {
                    rt.gateway
                        .stop_strategy(&StrategyId::new("C").unwrap(), "SYNTHETIC_SCOPE_STOP");
                }
                "revoke" => withdraw(rt),
                "deficit" | "open-replaced" | "late-manual" => {
                    let failure = capital::cold_sale::refresh_queued(rt).unwrap_err();
                    assert!(
                        failure.to_string().contains("COLD_WATCH_CHANGED"),
                        "{failure}"
                    );
                }
                "reader" => {
                    if rt.sessions.values().any(|s| {
                        s.role == PeerRole::Reader
                            && !s.reader_closed.load(std::sync::atomic::Ordering::Acquire)
                    }) {
                        return;
                    }
                }
                "gap" => {
                    if !rt.reader_sources.values().any(|r| r.last_cut_sequence == 3) {
                        return;
                    }
                    assert!(rt.sessions.values().any(|s| s.role == PeerRole::Reader
                        && !s.reader_closed.load(std::sync::atomic::Ordering::Acquire)));
                    let eth = InstrumentId::new("ETHUSDT").unwrap();
                    assert!(rt.execution_gaps.blocked(&eth));
                    assert!(!rt.execution_books.contains_key(&eth));
                    assert!(!rt.execution_book_sources.contains_key(&eth));
                    assert!(!rt
                        .execution_prices
                        .prices
                        .values()
                        .any(|price| price.instrument == eth));
                }
                "approval" | "revision" | "expiry" | "opening" => {}
                _ => panic!("unrecognized boundary"),
            }
            self.handled.set(true);
            self.barrier.release();
        }
        let result = self.lane.join("denied.json");
        if result.exists() || rt.journal.durable_prefix() != rt.core().seq() {
            return;
        }
        let (_, sale) = rt
            .core()
            .orders()
            .find(|(_, o)| o.auth_generation == 2)
            .unwrap();
        if sale.state.as_str() != "PROVEN_NOT_SENT" {
            return;
        }
        assert_eq!(sale.strategy.as_str(), "C");
        assert!(!sale.handed_off && !sale.writer_started && sale.venue_order_id.is_none());
        assert!(rt.gateway.is_stopped() && rt.stopped && rt.core().capital_domain_uncertain());
        assert_eq!(rt.gateway.attempted_count(), 1);
        assert_eq!(rt.gateway.send_started_count(), 0);
        assert_eq!(rt.gateway.sent_count(), 0);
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
            Cash::ZERO
        );
        let reasons = rt.gateway.not_sent_counts();
        let expected = match self.cut.as_str() {
            "stop" | "reader" | "revoke" => "STOP_CLOSED",
            "revision" | "approval" | "opening" => "STRATEGY_AUTHORIZATION_EXPIRED",
            _ => "RISK_RESTRICTED",
        };
        assert_eq!(reasons, vec![(expected.to_owned(), 1)]);
        let proof = Json::object()
            .set("reason", Json::str(expected))
            .set("head", Json::str(rt.journal.durable_digest().hex()))
            .set("sequence", Json::int(rt.core().seq() as i64));
        jsonutil::save_durable(&result, &proof).unwrap();
    }
}

pub(super) fn verify(
    cut: &str,
    lane: &Path,
    listener: &TcpListener,
    tls: &Arc<ServerConfig>,
    books: &Books,
    owner: &mut Owner,
    mut reader: TcpStream,
    cfg: &ServiceConfig,
    journal: &mut TcpStream,
    stream: &str,
) {
    let mut wire = StreamOwned::new(
        ServerConnection::new(tls.clone()).unwrap(),
        accept(listener),
    );
    while wire.conn.is_handshaking() {
        wire.conn.complete_io(&mut wire.sock).unwrap();
    }
    let parked = wait(owner, &lane.join("parked.json"));
    assert_eq!(parked.int_field("prefix"), Ok(26));
    match cut {
        "opening" => {
            let key = lane.join("service.json");
            let opening = jsonutil::load(&key).unwrap();
            let balances = opening.get("balances").unwrap().clone();
            assert_eq!(balances.str_field("USDT"), Ok("10000"));
            let changed = opening.set("balances", balances.set("USDT", Json::str("9999")));
            jsonutil::save_durable(&key, &changed).unwrap();
        }
        "revision" => {
            let key = lane.join("rc4-history-fixture.json");
            let data = jsonutil::load(&key)
                .unwrap()
                .set("credential_revision", Json::str("rotated fixture"));
            jsonutil::save_durable(&key, &data).unwrap();
        }
        "approval" => std::fs::remove_file(lane.join("consent.json")).unwrap(),
        "gap" => sale_reader::gap(&mut reader, cfg),
        "reader" => reader.shutdown(std::net::Shutdown::Both).unwrap(),
        "expiry" => thread::sleep(Duration::from_millis(1050)),
        "stop" | "deficit" | "open-replaced" | "late-manual" | "revoke" => {}
        _ => panic!("unknown interruption case"),
    }
    jsonutil::save_durable(&lane.join("interrupt.json"), &Json::object()).unwrap();
    if matches!(cut, "deficit" | "open-replaced" | "late-manual") {
        let mut data = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
        let wallet = verified_get(listener, tls, "/api/v3/account", None);
        let balances = data
            .wallet
            .get("balances")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                if cut == "deficit" && b.str_field("asset") == Ok("ETH") {
                    b.clone().set("free", Json::str("0.09"))
                } else if cut == "late-manual" && b.str_field("asset") == Ok("USDT") {
                    assert_eq!(b.str_field("free"), Ok("9969.99"));
                    assert_eq!(b.str_field("locked"), Ok("20"));
                    b.clone().set("free", Json::str("9959.99")).set("locked", Json::str("30"))
                } else {
                    b.clone()
                }
            })
            .collect();
        reply(
            wallet,
            Json::object()
                .set("canTrade", Json::Bool(true))
                .set("accountType", Json::str("SPOT"))
                .set("updateTime", data.wallet.get("updateTime").unwrap().clone())
                .set("balances", Json::array(balances)),
        );
        let opens = verified_get(listener, tls, "/api/v3/openOrders", None);
        if cut == "late-manual" {
            // Preserve 701 and 702. A third indistinguishable outside bid
            // locks another 10 USDT without changing total account equity.
            let third = data.orders[0].clone().set("orderId", Json::int(703));
            data.orders.push(third);
        }
        if cut == "open-replaced" {
            // Keep the current wallet and every liability term unchanged.
            let bid = data
                .orders
                .iter_mut()
                .find(|row| row.int_field("orderId") == Ok(701))
                .unwrap();
            assert_eq!(bid.str_field("symbol"), Ok("BTCUSDT"));
            *bid = bid.clone().set("orderId", Json::int(703));
        }
        reply(opens, Json::array(data.orders));
    }
    let mut first = [0u8; 1];
    match wire.read(&mut first) {
        Ok(0) => {}
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("expected peer EOF without order bytes at {cut}: {other:?}"),
    }
    let proof = wait(owner, &lane.join("denied.json"));
    let pin = Pin::from_journal(stream, &head(journal, stream)).unwrap();
    assert_eq!(
        pin.anchor.position.sequence,
        proof.uint_field::<u64>("sequence").unwrap()
    );
    assert_eq!(
        pin.anchor.position.event_id.hex(),
        proof.str_field("head").unwrap()
    );
    assert!(pin.anchor.position.sequence > 26);
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    finish_verified_owner(owner);
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    eprintln!(
        "LIVE_PG RC4 cut={cut} attempted=1 writes=0 http_bytes=0 reason={} prefix={} owner_exit=0",
        proof.str_field("reason").unwrap(),
        pin.anchor.position.sequence
    );
}
