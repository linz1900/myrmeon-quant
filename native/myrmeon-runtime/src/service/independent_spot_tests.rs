//! Local checks of the ordinary independent Spot rule and first-byte gate.
use super::*;
use crate::gateway::{
    FirstWrite, GatewayEvent, GatewayWriter, GatewayWriterConfig, SubmitAttemptOutcome,
    VenueTransport,
};
use myrmeon_core::event::TransportKind;
use myrmeon_core::fixed::{Cash, Qty};
use myrmeon_core::ids::{ClientOrderId, RiskDomainId, VenueId};
use myrmeon_core::time::AuthorityClockHandle;
use std::sync::{atomic::Ordering, mpsc, Mutex};
use std::time::Duration;

#[test]
fn independent_sale_joins_only_contiguous_idle_receipts() {
    let payload = Json::object()
        .set("actions", Json::int(0))
        .set("orders", Json::array(vec![]))
        .set(
            "original_proposal",
            Json::object().set("actions", Json::array(vec![Action::NoOrder.to_json()])),
        );
    assert!(idle_receipt(&payload));
    assert!(!idle_receipt(&payload.clone().set("actions", Json::int(1))));
    assert!(!idle_receipt(
        &payload
            .clone()
            .set("cancellations", Json::array(vec![Json::Null]))
    ));
    assert!(!idle_receipt(&payload.set("original_proposal", Json::Null)));
    let idle = Some((40, 42));
    assert!(idle_progress(idle, (75, 40), (77, 42)));
    assert!(idle_progress(idle, (76, 41), (77, 42)));
    assert!(!idle_progress(idle, (75, 40), (78, 42)));
    assert!(!idle_progress(idle, (75, 39), (78, 42)));
    assert!(!idle_progress(idle, (75, 40), (78, 43)));
    assert!(!idle_progress(None, (75, 40), (77, 42)));
    assert!(!idle_progress(idle, (75, 40), (75, 40)));
}

#[test]
fn independent_sale_crossing_is_inclusive_and_symmetric() {
    let p = |s| Price::parse(s).unwrap();
    for (held, rival, better, worse) in [
        (Side::Sell, Side::Buy, "104.99", "105.01"),
        (Side::Buy, Side::Sell, "105.01", "104.99"),
    ] {
        assert!(!crosses(held, p("105"), held, Some(p("105"))));
        assert!(!crosses(held, p("105"), rival, Some(p(better))));
        assert!(crosses(held, p("105"), rival, Some(p("105"))));
        assert!(crosses(held, p("105"), rival, Some(p(worse))));
        assert!(crosses(held, p("105"), rival, None));
    }
}

#[test]
fn independent_sale_cash_ioc_matches_one_signed_side_price_and_size() {
    let buy = RuleAction::BuyIoc {
        cash_bps: 5000,
        price_offset_bps: 100,
    };
    let sell = RuleAction::SellAllIoc {
        price_offset_bps: 100,
    };
    let p = |s| Price::parse(s).unwrap();
    let c = |s| Cash::parse(s).unwrap();
    let q = |s| Qty::parse(s).unwrap();
    assert_eq!(
        cash_ioc_terms(&buy, Side::Buy, p("100"), c("20.2")),
        Some((p("101"), q("0.1")))
    );
    assert_eq!(
        cash_ioc_terms(&sell, Side::Sell, p("100"), c("0.04")),
        Some((p("99"), q("0.04")))
    );
    assert_eq!(cash_ioc_terms(&sell, Side::Buy, p("100"), c("20.2")), None);
    assert_eq!(cash_ioc_terms(&buy, Side::Sell, p("100"), c("0.04")), None);
    assert_eq!(cash_ioc_terms(&buy, Side::Buy, p("100"), Cash::ZERO), None);
    assert_eq!(
        cash_ioc_terms(&sell, Side::Sell, p("100"), Cash::ZERO),
        None
    );
}

#[test]
fn independent_sale_rolled_back_delivery_cannot_revive_a_prefix() {
    let prefix = ReportPrefix::empty();
    assert!(prefix.current());
    assert!(!prefix.delivery.reports(vec![1, 2], |n| {
        assert!(!prefix.current());
        n == 1
    }));
    assert!(!prefix.current());
}

// Pause an ordinary Gateway transport immediately before the first syscall.
// A control run takes this same path and must actually write.
struct PausedPeer {
    ready: mpsc::Sender<()>,
    proceed: Mutex<mpsc::Receiver<()>>,
    wrote: AtomicBool,
}

impl VenueTransport for PausedPeer {
    fn endpoint(&self) -> String {
        "127.0.0.1:8888".into()
    }
    fn send_order(&self, _: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        // A would-block reply has not spent the first positive byte.
        assert_eq!(
            first(&mut || Err(std::io::ErrorKind::WouldBlock.into()))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        self.ready.send(()).unwrap();
        self.proceed
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        first(&mut || {
            assert!(!self.wrote.swap(true, Ordering::AcqRel));
            Ok(1)
        })?;
        Ok(())
    }
}

#[test]
fn independent_sale_buy_ioc_checks_queued_report_and_crossing_before_write() {
    for condition in ["clear", "report", "crossing", "revoke", "stop"] {
        let strategy = StrategyId::new("C").unwrap();
        let domain = RiskDomainId::new("spot-orders").unwrap();
        let (ready, waiting) = mpsc::channel();
        let (resume, proceed) = mpsc::channel();
        let peer = Arc::new(PausedPeer {
            ready,
            proceed: Mutex::new(proceed),
            wrote: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let mut writer = GatewayWriter::spawn(
            GatewayWriterConfig::new("isolated", Mode::LiveControlled, "desk", peer.endpoint())
                .with_risk_domain(domain.clone()),
            peer.clone(),
            AuthorityClockHandle::new("order-test"),
            Box::new(move |event| {
                let _ = tx.send(event);
            }),
        );
        let lease = Digest::of(b"lease");
        writer.bind_capital_lease(&strategy, lease, jsonutil::now_ns() + 5_000_000_000, None);
        writer.set_capital_risk_blocked(true);
        writer.set_risk_fence(crate::account_watch::Fence {
            valid_until: Some(i64::MAX),
            proof_generation: Some(1),
            ..Default::default()
        });
        let order = ApprovedOrderRef {
            buy_budget: None,
            native_order: None,
            perp_estimate: None,
            close_authority_ref: None,
            mode: Mode::LiveControlled,
            domain,
            logical_order_id: LogicalOrderId(Digest::of(b"order")),
            client_order_id: ClientOrderId::from_encoded("spot-order").unwrap(),
            logical_payload_digest: Digest::of(b"payload"),
            economic_revision: 1,
            deadline_mono_ns: i64::MAX,
            auth_generation: 1,
            risk_contract_version: "risk/1".into(),
            strategy_instance: strategy.clone(),
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side: Side::Buy,
            price: Price::parse("100").unwrap(),
            qty: Qty::parse("0.1").unwrap(),
            reserved_cash: Cash::parse("10.01").unwrap(),
            reserved_qty: Qty::ZERO,
            reserved_fee: Cash::ZERO,
            perp_options: Default::default(),
        };
        let reports = ReportPrefix::empty();
        let delivery = reports.delivery.clone();
        let permit = Permit {
            order: order.clone(),
            lease,
            observed_ms: jsonutil::now_ns() / 1_000_000,
            expires_mono_ns: i64::MAX,
            reader_closed: Arc::new(AtomicBool::new(false)),
            target: WriterTarget {
                reports,
                fence: writer.independent_fence(&strategy),
                mode: order.mode,
                account: "desk".into(),
                endpoint: peer.endpoint(),
            },
        };
        assert_eq!(
            writer.submit_independent_spot(permit),
            SubmitAttemptOutcome::PendingHandoff
        );
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        match condition {
            "clear" => {}
            "report" => assert!(delivery.reports(vec![1], |_| true)),
            "crossing" => {
                assert!(crosses(
                    order.side,
                    order.price,
                    Side::Sell,
                    Some(order.price)
                ));
                writer.invalidate_independent_spot();
            }
            "revoke" => writer.close_capital_lease(&strategy),
            "stop" => {
                writer.stop();
            }
            _ => unreachable!(),
        }
        resume.send(()).unwrap();
        let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("missing local disposition");
        };
        assert_eq!(fact.logical_order_id, order.logical_order_id);
        assert_eq!(
            fact.kind,
            if condition == "clear" {
                TransportKind::WriterStarted
            } else {
                TransportKind::ProvenNotSent
            },
            "{condition}"
        );
        writer.shutdown();
        assert_eq!(
            peer.wrote.load(Ordering::Acquire),
            condition == "clear",
            "{condition}"
        );
    }
}
