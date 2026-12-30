use super::*;
use crate::core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig};
use crate::event::{Action, DecisionReceipt, Disposition};
use crate::ids::{
    ChannelId, DecisionKey, DecisionSlot, Digest, LogicalRunId, Mode, ScopeId, TriggerKey,
};
use crate::risk::{CapitalAuthorization, RiskLimits};
use crate::time::{MonoTime, TimelineId};

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn level(qty: &str, price: &str) -> Level {
    Level {
        qty: Qty::parse(qty).unwrap(),
        price: Price::parse(price).unwrap(),
    }
}

struct Run {
    core: EconomicCore,
    venue: SimVenueState,
    strategy: StrategyId,
    logical: LogicalTime,
    mono: MonoTime,
}

impl Run {
    fn new(mode: Mode, amount: &str, bps: i64) -> Self {
        let descriptor = descriptor_for(
            "dom-sim",
            "risk-sim",
            mode,
            "sim",
            "acct-sim",
            "BTCUSDT",
            Product::Spot,
            &["BTC", "USDT"],
        )
        .unwrap();
        let base = AssetId::new("BTC").unwrap();
        let quote = AssetId::new("USDT").unwrap();
        let fee_bps = Bps::new(bps).unwrap();
        let venue = SimVenueState::new(
            descriptor.venue.clone(),
            descriptor.account.clone(),
            descriptor.instrument.clone(),
            base.clone(),
            quote.clone(),
            cash("1"),
            Cash::ZERO,
            FeeSchedule { taker_bps: fee_bps },
        );
        let timeline = TimelineId::new("f4").unwrap();
        let config = EconomicCoreConfig {
            descriptor,
            base,
            quote: quote.clone(),
            fee_bps,
            limits: RiskLimits {
                max_order_notional: cash("10"),
                min_order_notional: cash("0.1"),
                max_in_flight_notional: cash("10"),
                max_open_orders: 8,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: None,
            },
            capital: CapitalAuthorization::fixed(cash("10")),
            client_namespace: "acct.run".into(),
            logical_run: LogicalRunId::new("run-1").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        let strategy = StrategyId::new("s1").unwrap();
        core.install_balance(&quote, cash(amount)).unwrap();
        core.allocate(&strategy, &quote, cash(amount)).unwrap();
        Self {
            core,
            venue,
            strategy,
            logical: LogicalTime::new(timeline, 1000),
            mono: MonoTime {
                boot_namespace: "f4".into(),
                ticks_ns: 1000,
            },
        }
    }

    fn admit(&mut self, side: Side, limit: Price, slot: u32) -> DecisionReceipt {
        let cfg = self.core.config();
        let trigger = TriggerKey {
            mode: cfg.descriptor.mode,
            logical_run: cfg.logical_run.clone(),
            scope: ScopeId::new("sim-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let revision = self.core.financial_revision();
        let key = DecisionKey {
            strategy_id: self.strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: revision,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref(
            "sim-BTCUSDT",
            u64::from(slot) + 1,
            &self.logical.timeline_id,
        )
        .unwrap();
        let proposal = proposal_for(
            key,
            trigger,
            cut,
            self.strategy.clone(),
            cfg.logical_run.clone(),
            1,
            revision,
            vec![Action::PlaceIoc {
                venue: cfg.descriptor.venue.clone(),
                instrument: cfg.descriptor.instrument.clone(),
                product: Product::Spot,
                side,
                price: limit,
                qty: Qty::parse("1").unwrap(),
            }],
        );
        self.core
            .admit(&proposal, &self.logical, &self.mono, Some(limit))
            .unwrap()
    }

    fn execute(&mut self, receipt: &DecisionReceipt) {
        for report in self.reports(receipt) {
            self.core
                .apply_report(&report, &self.logical, &self.mono)
                .unwrap();
        }
    }

    fn reports(&mut self, receipt: &DecisionReceipt) -> Vec<VenueReport> {
        assert_eq!(receipt.disposition, Disposition::Accepted);
        let order = &receipt.order_refs[0];
        let reports = self
            .venue
            .submit_ioc(
                &order.client_order_id,
                order.side,
                order.price,
                order.qty,
                self.logical.clone(),
            )
            .unwrap();
        assert_eq!(reports.last().unwrap().kind, VenueReportKind::Filled);
        reports
    }

    fn buy(&mut self, asks: Vec<Level>) {
        let limit = asks.last().unwrap().price;
        self.venue.apply_market(vec![], asks, None).unwrap();
        let buy = self.admit(Side::Buy, limit, 1);
        assert_eq!(buy.disposition, Disposition::Accepted);
        assert_eq!(
            self.core
                .ledger()
                .allocated_free(&self.venue.quote)
                .unwrap(),
            Cash::ZERO
        );
        self.execute(&buy);
    }
}

#[test]
fn f4_exact_cash_split_buy_can_be_sold_without_debt() {
    let mut run = Run::new(Mode::Paper, "1.00000002", 0);
    let mut replay = run.core.clone();
    run.buy(vec![
        level("0.25", "1.00000001"),
        level("0.75", "1.00000002"),
    ]);
    let debt = run
        .core
        .ledger()
        .strategy(&run.strategy)
        .unwrap()
        .assets
        .balance(&run.venue.quote)
        .settlement_due;
    let received = run.venue.ledger.unallocated(&run.venue.quote);
    run.venue
        .apply_market(vec![level("1", "1")], vec![], None)
        .unwrap();
    let sale = run.admit(Side::Sell, Price::parse("1").unwrap(), 2);
    assert_eq!(
        (debt, received, &sale.disposition),
        (Cash::ZERO, cash("1.00000002"), &Disposition::Accepted)
    );
    run.execute(&sale);
    assert!(!run.core.has_unresolved_settlement());
    assert_eq!(
        run.core.ledger().total(&run.venue.quote).unwrap(),
        cash("1")
    );
    assert_eq!(
        run.venue.ledger.unallocated(&run.venue.quote),
        cash("0.00000002")
    );
    replay.replay_events(&run.core.drain_events()).unwrap();
    assert_eq!(replay.semantic_digest(), run.core.semantic_digest());
}

#[test]
fn f4_ten_bps_split_and_merged_conserve_principal_and_fees() {
    for asks in [
        vec![level("0.50000002", "0.99999999"), level("0.49999998", "1")],
        vec![level("1", "1")],
    ] {
        let mut run = Run::new(Mode::Backtest, "1.001", 10);
        let mut replay = run.core.clone();
        run.buy(asks);
        let book = run.core.ledger().strategy(&run.strategy).unwrap();
        let debt = book.assets.balance(&run.venue.quote).settlement_due;
        let received = run.venue.ledger.unallocated(&run.venue.quote);
        let fee = run
            .venue
            .trades
            .iter()
            .try_fold(Cash::ZERO, |sum, t| sum.checked_add(t.fee))
            .unwrap();
        assert_eq!(
            (
                debt,
                received.checked_sub(fee).unwrap(),
                fee,
                book.fees_paid
            ),
            (Cash::ZERO, cash("1"), cash("0.001"), cash("0.001"))
        );
        if run.venue.trades.len() == 2 {
            let rows = &run.venue.trades;
            assert_eq!(rows[0].gross_quote, Some(cash("0.50000002")));
            assert_eq!(rows[1].gross_quote, Some(cash("0.49999998")));
            assert_eq!(rows[0].fee, cash("0.00050001"));
            assert_eq!(rows[1].fee, cash("0.00049999"));
        }
        replay.replay_events(&run.core.drain_events()).unwrap();
        assert_eq!(replay.semantic_digest(), run.core.semantic_digest());
    }
}

#[test]
fn f4_paper_lower_fee_releases_surplus_and_recovers_from_the_same_tape() {
    let mut run = Run::new(Mode::Paper, "1.001", 10);
    run.venue.fees.taker_bps = Bps::new(5).unwrap();
    run.venue
        .apply_market(
            vec![],
            vec![level("0.50000002", "0.99999999"), level("0.49999998", "1")],
            None,
        )
        .unwrap();
    let buy = run.admit(Side::Buy, Price::parse("1").unwrap(), 1);
    run.core.drain_events();
    let mut recovered = run.core.clone();
    let mut replay = recovered.clone();
    run.execute(&buy);
    let tape = crate::core::ObservedVenueState {
        trades: run.venue.trades.clone(),
        ..Default::default()
    };
    let result = recovered.reconcile(&tape, &run.logical, &run.mono).unwrap();
    assert_eq!(result.installed_fills.len(), 2);
    assert!(result.unresolved_fills.is_empty());
    replay.replay_events(&recovered.drain_events()).unwrap();
    assert_eq!(replay.semantic_digest(), recovered.semantic_digest());
    let quote = &run.venue.quote;
    assert_eq!(run.venue.ledger.unallocated(quote), cash("1.0005"));
    for core in [&run.core, &recovered, &replay] {
        assert_eq!(core.ledger().allocated_free(quote).unwrap(), cash("0.0005"));
        assert_eq!(core.ledger().allocated_reserved(quote).unwrap(), Cash::ZERO);
        assert_eq!(
            core.ledger().strategy(&run.strategy).unwrap().fees_paid,
            cash("0.0005")
        );
        assert!(!core.has_unresolved_settlement());
    }
    let mut changed = tape;
    changed.trades[1].gross_quote = None;
    let conflict = recovered
        .reconcile(&changed, &run.logical, &run.mono)
        .unwrap();
    assert!(!conflict.unresolved_fills.is_empty());
    assert_eq!(
        recovered.ledger().to_state_json(),
        run.core.ledger().to_state_json()
    );
}

#[test]
fn f4_legacy_missing_amounts_replay_exactly_but_cannot_mix_with_cumulative_reports() {
    let mut run = Run::new(Mode::Paper, "1.00000002", 0);
    run.venue
        .apply_market(
            vec![],
            vec![level("0.25", "1.00000001"), level("0.75", "1.00000002")],
            None,
        )
        .unwrap();
    let mut replay = run.core.clone();
    let buy = run.admit(Side::Buy, Price::parse("1.00000002").unwrap(), 1);
    let [ack, first, second]: [VenueReport; 3] = run.reports(&buy).try_into().unwrap();
    assert_eq!(first.gross_quote, Some(cash("0.25000001")));
    assert_eq!(second.gross_quote, Some(cash("0.75000001")));
    let apply = |core: &mut EconomicCore, report: &VenueReport| {
        core.apply_report(report, &run.logical, &run.mono)
    };
    apply(&mut run.core, &ack).unwrap();
    let mut current = run.core.clone();
    apply(&mut current, &first).unwrap();
    for (amount, fee) in [
        (None, Cash::ZERO),
        (Some(cash("0.75000002")), Cash::ZERO),
        (second.gross_quote, cash("0.00000001")),
    ] {
        let mut forged = second.clone();
        forged.gross_quote = amount;
        forged.fee = fee;
        let mut trial = current.clone();
        assert!(apply(&mut trial, &forged).is_err());
        assert_eq!(
            trial.ledger().to_state_json(),
            current.ledger().to_state_json()
        );
    }
    let mut old = first;
    old.gross_quote = None;
    apply(&mut run.core, &old).unwrap();
    let mut mixed = run.core.clone();
    assert!(apply(&mut mixed, &second).is_err());
    let mut old = second;
    old.gross_quote = None;
    apply(&mut run.core, &old).unwrap();
    replay.replay_events(&run.core.drain_events()).unwrap();
    assert_eq!(replay.semantic_digest(), run.core.semantic_digest());
    assert_eq!(
        replay
            .ledger()
            .strategy(&run.strategy)
            .unwrap()
            .assets
            .balance(&run.venue.quote)
            .settlement_due,
        cash("0.00000001")
    );
}

#[test]
fn f4_spot_sell_and_base_fees_are_prefix_differences_and_depth_is_preserved() {
    let mut book = SimulatedBook::default();
    let fees = FeeSchedule {
        taker_bps: Bps::new(10).unwrap(),
    };
    let one = Qty::parse("1").unwrap();
    let limit = Price::parse("1").unwrap();
    let bids = [
        level("0.50000002", "1.00000003"),
        level("0.49999998", "1.00000002"),
    ];
    book.observe(&bids, &[]).unwrap();
    let result = book
        .quote_spot_ioc(Side::Sell, limit, one, &fees, &SpotFeePolicy::Base)
        .unwrap();
    assert_eq!(result.fills.len(), 2);
    assert_eq!(result.fills[0].principal, cash("0.50000003"));
    assert_eq!(result.fills[1].principal, cash("0.49999999"));
    assert_eq!(result.fee_total(), cash("0.001"));
    let asks = [level("0.00000001", "0.1"), level("1", "1")];
    book.observe(&[], &asks).unwrap();
    let tiny = book
        .quote_spot_ioc(Side::Buy, limit, one, &fees, &SpotFeePolicy::Quote)
        .unwrap();
    assert_eq!(tiny.status, MatchStatus::ZeroFilled);
    assert_eq!(book.best_remaining_price(Side::Buy), Some(asks[0].price));
}

#[test]
fn f4_unsettleable_first_level_preserves_depth_and_counterparty() {
    for (side, price, bps, policy) in [
        (Side::Buy, "1", 10, SpotFeePolicy::Base),
        (Side::Sell, "1.1", 10_000, SpotFeePolicy::Quote),
    ] {
        let mut run = Run::new(Mode::Paper, "1", bps);
        let venue = &mut run.venue;
        venue.fee_policy = policy;
        let first = level("0.00000001", price);
        let (bids, asks, limit) = match side {
            Side::Buy => (vec![], vec![first.clone(), level("1", "2")], "2"),
            Side::Sell => (vec![first.clone(), level("1", "1")], vec![], "1"),
        };
        venue.apply_market(bids, asks, None).unwrap();
        let before = venue.ledger.to_state_json();
        let reports = venue
            .submit_ioc(
                &ClientOrderId::new("tiny", 1).unwrap(),
                side,
                Price::parse(limit).unwrap(),
                Qty::parse("1").unwrap(),
                run.logical.clone(),
            )
            .unwrap();
        assert_eq!(reports.last().unwrap().kind, VenueReportKind::Canceled);
        assert_eq!(
            venue.markets[&venue.instrument].best_remaining_price(side),
            Some(first.price)
        );
        assert_eq!(venue.ledger.to_state_json(), before);
        assert!(venue.trades.is_empty());
    }
}
