//! Test-only original writer and independent scripted history peers.
//! Each real Gateway first-write guard is forwarded
//! once to the native adapter. The fixture never creates a VenueReport.
use super::*;
use myrmeon_core::event::VenueReport;

#[cfg(feature = "capital-controlled-fixtures")]
pub(in crate::binance) fn verified_fixture_writer(client: &Client) -> bool {
    !client.scope.live
        && client.scope.account.as_str() == "synthetic"
        && client.scope.venue.as_str() == "binance"
        && client.key.as_str() == "fixture-rv1-writer"
        && matches!(client.http.target, wire::Target::Controlled(addr) if addr.ip().is_loopback())
        && client
            .credential
            .as_ref()
            .is_some_and(|lease| lease.can_write && lease.require_scope("7819").is_ok())
}

struct PendingAck {
    listener: TcpListener,
    transport: Arc<BinanceTransport>,
    peer: std::thread::JoinHandle<()>,
    received: mpsc::Receiver<VenueAdapterEvent>,
}

pub(crate) struct PlacementPeer {
    writer: Option<ServiceConfig>,
    timeline: TimelineId,
    at: i64,
    calls: AtomicUsize,
    cancels: AtomicUsize,
    pending: Mutex<Option<PendingAck>>,
}

impl PlacementPeer {
    #[cfg(feature = "capital-controlled-fixtures")]
    pub(crate) fn read_cut(
        input: &myrmeon_core::core::SpotInventoryScan,
        statement: &Json,
    ) -> (myrmeon_core::core::SpotInventoryScan, Json) {
        let symbols = statement.get("symbols").unwrap();
        let wallet = input.wallet.canonical_string();
        let opens = Json::array(input.pages[0].orders.clone()).canonical_string();
        let mut script: Vec<ExchangeDialogue> = vec![
            ("GET", "/api/v3/account", vec![], wallet.clone()),
            ("GET", "/api/v3/openOrders", vec![], opens.clone()),
        ];
        for forward in [true, false] {
            for symbol in ["BTCUSDT", "ETHUSDT"] {
                for (key, route, cursor) in [
                    ("allOrders", "/api/v3/allOrders", "orderId"),
                    ("myTrades", "/api/v3/myTrades", "fromId"),
                ] {
                    let data = symbols.get(symbol).unwrap().get(key).unwrap();
                    let mut fields = vec![("symbol", symbol), ("limit", "1000")];
                    if forward {
                        fields.push((cursor, "0"));
                    }
                    script.push(("GET", route, fields, data.canonical_string()));
                }
            }
        }
        script.push(("GET", "/api/v3/openOrders", vec![], opens));
        script.push(("GET", "/api/v3/account", vec![], wallet));
        assert_eq!(script.len(), 12);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (address, peer) =
            scripted_order_listener(listener.try_clone().unwrap(), script, "local", |_, _| {});
        let mut scoped = scope(Product::Spot);
        scoped.account = AccountId::new("synthetic").unwrap();
        scoped
            .instruments
            .insert(InstrumentId::new("ETHUSDT").unwrap());
        let reader =
            native_client_with_scope(address, scoped, Arc::new(|_| panic!("read-only fixture")));
        let cut = reader.rv1_fixture_cut().unwrap();
        peer.join().unwrap();
        drop(reader);
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        cut
    }

    pub(crate) fn new(timeline: TimelineId, at: i64, mut writer: Option<ServiceConfig>) -> Self {
        if let Some(cfg) = &mut writer {
            assert_eq!(cfg.mode, Mode::LiveControlled);
            assert_eq!(cfg.account, "synthetic");
            cfg.scope =
                myrmeon_core::ids::ScopeId::new(format!("{}-{}", cfg.venue_name, cfg.instrument))
                    .unwrap();
        }
        Self {
            writer,
            timeline,
            at,
            calls: AtomicUsize::new(0),
            cancels: AtomicUsize::new(0),
            pending: Mutex::new(None),
        }
    }

    pub(crate) fn ack(&self, order: &ApprovedOrderRef, id: i64, at: i64) -> VenueReport {
        let PendingAck {
            listener,
            transport,
            peer,
            received,
        } = self.pending.lock().unwrap().take().unwrap();
        let VenueAdapterEvent::Reports(events) =
            received.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected a placement response");
        };
        peer.join().unwrap();
        drop(transport);
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let [ack]: [VenueReport; 1] = events.try_into().unwrap();
        assert_eq!(ack.kind, Kind::Accepted);
        assert_eq!(ack.provenance, myrmeon_core::oms::CONTROLLED_SPOT_PLACEMENT);
        assert_eq!(ack.client_order_id, order.client_order_id.as_str());
        assert_eq!(ack.venue_order_id, id.to_string());
        assert_eq!(ack.time.ticks_ns, at * 1_000_000);
        ack
    }

    pub(crate) fn finished(&self, expected: usize) {
        assert_eq!(self.calls.load(Ordering::SeqCst), expected);
        assert_eq!(self.cancels.load(Ordering::SeqCst), 0);
        assert!(self.pending.lock().unwrap().is_none());
    }
}

impl VenueTransport for PlacementPeer {
    fn send_cancel(
        &self,
        _: &myrmeon_core::cancel::CancelIntent,
        _: &mut FirstWrite<'_>,
    ) -> io::Result<()> {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        Err(io::ErrorKind::Unsupported.into())
    }

    fn endpoint(&self) -> String {
        "fixture://rv1-placement".into()
    }

    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> io::Result<()> {
        let mut pending = self.pending.lock().unwrap();
        assert!(pending.is_none());
        let (id, delta, side, qty) = [
            (701, 0, "BUY", "0.1"),
            (702, 0, "BUY", "0.1"),
            (703, 0, "BUY", "0.1"),
            (705, 10, "SELL", "0.06"),
            (706, 13, "BUY", "0.1"),
            (707, 13, "SELL", "0.04"),
        ][self.calls.fetch_add(1, Ordering::SeqCst)];
        let alias = message.str_field("client_order_id").unwrap();
        let body = Json::parse(r#"{"symbol":"BTCUSDT","price":"100","type":"LIMIT","timeInForce":"GTC","executedQty":"0","cummulativeQuoteQty":"0","status":"NEW","orderListId":-1}"#).unwrap()
            .set("clientOrderId",Json::str(alias)).set("side",Json::str(side))
            .set("origQty",Json::str(qty)).set("orderId",Json::int(id))
            .set("transactTime",Json::int(self.at+delta));
        let expected = [
            ("symbol", "BTCUSDT"),
            ("side", side),
            ("quantity", qty),
            ("price", "100"),
            ("type", "LIMIT"),
            ("timeInForce", "GTC"),
            ("newClientOrderId", alias),
            ("newOrderRespType", "FULL"),
        ]
        .into_iter()
        .map(|(k, v)| (k, v.to_owned()))
        .collect();
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let mut script = Vec::new();
        let key = if self.writer.is_some() {
            script.push(("GET","/api/v3/account",vec![],r#"{"accountType":"SPOT","uid":7819,"balances":[{"asset":"USDT","free":"10000","locked":"0"}]}"#.to_owned()));
            "fixture-rv1-writer"
        } else {
            "local"
        };
        script.push(("POST", "/api/v3/order", expected, body.canonical_string()));
        let (address, peer) =
            scripted_order_listener(listener.try_clone()?, script, key, |_, _| {});
        let (tx, received) = mpsc::channel();
        let mut scoped = scope(Product::Spot);
        scoped.account = AccountId::new("synthetic").unwrap();
        scoped.timeline = self.timeline.clone();
        let sink: Sink = Arc::new(move |e| tx.send(e).is_ok());
        let transport = if let Some(cfg) = &self.writer {
            let ca = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/binance_fixture/ca.der");
            let target = Json::object()
                .set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
                .set("addr", Json::str(address.to_string()))
                .set("ca_der", Json::str(ca.to_str().unwrap()))
                .set("credential_ref", Json::str("synthetic"))
                .set("credential_revision", Json::int(1))
                .set("recv_window_ms", Json::int(5000));
            let native = NativeConfig::parse(&target).unwrap().unwrap();
            let transport = BinanceTransport::new(cfg, &native, sink, false).unwrap();
            assert!(transport.credentials_allow_writes() && transport.client.credential.is_some());
            transport
        } else {
            native_client_with_scope(address, scoped, sink)
        };
        transport.send_order(message, first)?;
        *pending = Some(PendingAck {
            listener,
            transport,
            peer,
            received,
        });
        Ok(())
    }
}
