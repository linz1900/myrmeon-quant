//! Run the same externally measured financial facts through PAPER and BACKTEST.
mod common;

use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::{ApprovedOrderRef, SpotFeePolicy, VenueReportKind};
use myrmeon_core::fixed::{Bps, Cash};
use myrmeon_core::ids::{ActionIndex, LogicalOrderId, Mode, Product, Side};
use myrmeon_core::json::Json;
use myrmeon_core::perp::{PerpMarginParams, PerpOrderOptions};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use common::{asset, config, fill_report, make_proposal, strategy, Fixture};

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

struct Run {
    fixture: Fixture,
    opening: Json,
    states: Vec<Json>,
    product: Product,
}

impl Run {
    fn new(mode: Mode, product: Product, fees: SpotFeePolicy) -> Self {
        let timeline = TimelineId::new("canonical-input").unwrap();
        let mut config = config(product, "BTCUSDT");
        config.descriptor.mode = mode;
        if let SpotFeePolicy::Third { asset, .. } = &fees {
            config.descriptor.settlement_assets.push(asset.clone());
        }
        config.descriptor.spot_fees = fees;
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        if product == Product::Perpetual {
            core.set_perp_margin_params(PerpMarginParams::new(Bps(1000), Bps(500)).unwrap())
                .unwrap();
        }
        let id = strategy("s1");
        for (currency, amount) in [("USDT", "1000"), ("BNB", "1")] {
            core.install_balance(&asset(currency), cash(amount))
                .unwrap();
            core.allocate(&id, &asset(currency), cash(amount)).unwrap();
        }
        let opening = core.to_state_json();
        let fixture = Fixture {
            core,
            strategy: id,
            timeline: timeline.clone(),
            logical: LogicalTime::new(timeline, 1000),
            mono: MonoTime::new("controlled-boot", 1000),
        };
        Self {
            fixture,
            opening,
            states: vec![],
            product,
        }
    }

    fn capture(&mut self) {
        let core = &self.fixture.core;
        let mut orders: Vec<_> = core
            .orders()
            .map(|(_, o)| {
                // A mode-separated TriggerKey determines a distinct logical order digest.
                // Verify that binding at installation, then compare all other order fields.
                (
                    o.client_order_id.as_str(),
                    o.to_state_json()
                        .set("id", Json::str(o.client_order_id.as_str())),
                )
            })
            .collect();
        orders.sort_by_key(|(client, _)| *client);
        self.states.push(
            Json::object()
                .set(
                    "orders",
                    Json::array(orders.into_iter().map(|(_, o)| o).collect()),
                )
                .set("ledger", core.ledger().to_state_json())
                .set("perp", core.perp().to_state_json())
                .set("revision", Json::int(core.financial_revision() as i64))
                .set("seq", Json::int(core.seq() as i64)),
        );
    }

    fn place(
        &mut self,
        slot: u32,
        side: Side,
        price: &str,
        qty: &str,
        reduce: bool,
    ) -> ApprovedOrderRef {
        let f = &mut self.fixture;
        let mut request = make_proposal(
            f,
            &f.strategy,
            slot,
            side,
            price,
            qty,
            self.product,
            "BTCUSDT",
        );
        request.trigger_key.mode = f.core.config().descriptor.mode;
        request.decision_key.trigger_digest = request.trigger_key.digest();
        let options = if reduce {
            vec![PerpOrderOptions::reduce_only()]
        } else {
            vec![]
        };
        let receipt = if self.product == Product::Perpetual {
            f.core
                .admit_perp(&request, &f.logical, &f.mono, None, &options)
        } else {
            f.core.admit(&request, &f.logical, &f.mono, None)
        }
        .unwrap();
        let order = receipt
            .order_refs
            .into_iter()
            .next()
            .expect("accepted canonical order");
        assert_eq!(
            order.logical_order_id,
            LogicalOrderId::derive(
                &request.decision_key,
                ActionIndex(0),
                &order.venue,
                &order.instrument,
                side
            )
        );
        self.capture();
        order
    }

    fn report(
        &mut self,
        order: &ApprovedOrderRef,
        kind: VenueReportKind,
        qty: &str,
        price: &str,
        fee: &str,
        currency: &str,
        trade: &str,
        at: i64,
        visible: i64,
    ) {
        let f = &mut self.fixture;
        f.logical = LogicalTime::new(f.timeline.clone(), visible);
        f.mono = MonoTime::new("controlled-boot", visible);
        let mut r = fill_report(f, order, kind, qty, price, fee, trade, "BTCUSDT");
        r.time = LogicalTime::new(f.timeline.clone(), at);
        r.fee_asset = asset(currency);
        if !matches!(
            kind,
            VenueReportKind::Filled | VenueReportKind::PartiallyFilled
        ) {
            r.native_trade_id = None;
        }
        f.core.apply_report(&r, &f.logical, &f.mono).unwrap();
        self.capture();
    }

    fn recover(&mut self) {
        let mut restored = EconomicCore::from_state_json(&self.opening).unwrap();
        restored
            .replay_events(&self.fixture.core.drain_events())
            .unwrap();
        assert_eq!(
            restored.semantic_digest(),
            self.fixture.core.semantic_digest()
        );
        self.opening = restored.to_state_json();
        self.fixture.core = restored;
        self.capture();
    }

    fn free(&self, name: &str) -> Cash {
        self.fixture
            .core
            .ledger()
            .strategy(&self.fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset(name))
            .free
    }
}

fn spot(mode: Mode, third: bool) -> Vec<Json> {
    let policy = if third {
        SpotFeePolicy::Third {
            asset: asset("BNB"),
            max_per_order: cash("0.3"),
        }
    } else {
        SpotFeePolicy::Base
    };
    let mut r = Run::new(mode, Product::Spot, policy);
    let o = r.place(1, Side::Buy, "100", "1", false);
    let projected=r.fixture.core.strategy_position(&r.fixture.strategy,&o.instrument).unwrap();
    assert_eq!(projected,(Cash::ZERO,if third {Some(cash("1"))} else {None}));
    let currency = if third { "BNB" } else { "BTC" };
    let fee = if third { "0.1" } else { "0.0004" };
    r.report(
        &o,
        VenueReportKind::Unknown,
        "0",
        "0",
        "0",
        currency,
        "",
        1010,
        1020,
    );
    assert!(r
        .fixture
        .core
        .order(&o.logical_order_id)
        .unwrap()
        .reserved_cash
        .is_positive());
    r.recover();
    r.report(
        &o,
        VenueReportKind::PartiallyFilled,
        "0.4",
        "100",
        fee,
        currency,
        "native-A",
        1017,
        1040,
    );
    r.report(
        &o,
        VenueReportKind::Canceled,
        "1",
        "0",
        "0",
        currency,
        "",
        1035,
        1050,
    );
    r.recover();
    let fee = if third { "0.2" } else { "0.0006" };
    r.report(
        &o,
        VenueReportKind::Filled,
        "0.6",
        "100",
        fee,
        currency,
        "native-B",
        1032,
        1060,
    );
    r.report(
        &o,
        VenueReportKind::Filled,
        "0.6",
        "100",
        fee,
        currency,
        "native-B",
        1032,
        1070,
    );
    r.recover();
    assert_eq!(r.free("USDT"), cash("900"));
    assert_eq!(r.free("BTC"), cash(if third { "1" } else { "0.999" }));
    assert_eq!(r.free("BNB"), cash(if third { "0.7" } else { "1" }));
    let order = r.fixture.core.order(&o.logical_order_id).unwrap();
    assert_eq!(order.filled_qty, cash("1"));
    assert_eq!(
        order.fills.iter().map(|x| x.at_ns).collect::<Vec<_>>(),
        [1017, 1032]
    );
    assert_eq!(order.fills.len(), 2);
    r.states
}

fn perp(mode: Mode) -> Vec<Json> {
    let mut r = Run::new(mode, Product::Perpetual, SpotFeePolicy::Quote);
    let o = r.place(1, Side::Buy, "100", "2", false);
    r.report(
        &o,
        VenueReportKind::Filled,
        "2",
        "100",
        "0.2",
        "USDT",
        "open",
        1010,
        1020,
    );
    assert_eq!(r.fixture.core.strategy_position(&r.fixture.strategy,&o.instrument),Some((cash("2"),Some(cash("2")))));
    assert_eq!(r.free("USDT"), cash("979.8"));
    let close = r.place(2, Side::Sell, "110", "2", true);
    assert_eq!(r.fixture.core.strategy_position(&r.fixture.strategy,&o.instrument),Some((cash("2"),Some(Cash::ZERO))));
    r.report(
        &close,
        VenueReportKind::PartiallyFilled,
        "1",
        "110",
        "0.11",
        "USDT",
        "close1",
        1030,
        1040,
    );
    r.recover();
    r.report(
        &close,
        VenueReportKind::Filled,
        "1",
        "110",
        "0.11",
        "USDT",
        "close2",
        1050,
        1060,
    );
    assert_eq!(r.free("USDT"), cash("1019.58"));
    let pos = r
        .fixture
        .core
        .perp()
        .position(&r.fixture.strategy, &o.instrument)
        .unwrap();
    assert!(pos.is_flat());
    assert_eq!(pos.realized_pnl, cash("20"));
    r.recover();
    r.states
}

#[test]
fn canonical_financial_facts_match_in_paper_and_backtest() {
    let mut paths = Vec::new();
    for third in [false, true] {
        let path = spot(Mode::Paper, third);
        assert_eq!(path, spot(Mode::Backtest, third));
        paths.push(Json::array(path));
    }
    let path = perp(Mode::Paper);
    assert_eq!(path, perp(Mode::Backtest));
    paths.push(Json::array(path));
    let digest = myrmeon_core::Digest::of_json(&Json::array(paths));
    // Aggregate of pre-extraction posted orders, balances, positions and cursors.
    assert_eq!(digest.hex(), "549ca6c6bf1a272b6f4f3986f04ace202da4c44423b9c229effecbd2f6d6b19d");
}
