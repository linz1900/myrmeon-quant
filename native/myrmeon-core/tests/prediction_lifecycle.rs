//! One controlled Core with an in-memory counterparty. The fixture supplies
//! market metadata, synthetic log identities and a finalized adapter fact.
//! It neither discovers the winner nor verifies a chain or wallet allowance.
mod common;

use common::{asset, config, make_proposal, spot_core, strategy, transport_start, Fixture};
use myrmeon_core::{
    core::EconomicCore,
    event::{Action, ClaimPosition, DomainEvent, Level, VenueReportKind as K},
    ids::{Product, Side},
    ledger::Balance,
    simulation::{FeeSchedule, SimVenueState},
    Bps, Cash, Digest, InstrumentId, Json, Mode, Price, Qty, VenueId,
};

const YES: &str = "pm.event7.yes";
const NO: &str = "pm.event7.no";
const WALLET: &str = "0x000000000000000000000000000000000000000a";
const PRODUCT: Product = Product::PredictionClaim;

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn id(s: &str) -> InstrumentId {
    InstrumentId::new(s).unwrap()
}
fn level(price: &str, qty: &str) -> Level {
    Level {
        price: Price::parse(price).unwrap(),
        qty: Qty::parse(qty).unwrap(),
    }
}

fn setup() -> (Fixture, SimVenueState) {
    let mut f = spot_core();
    // Register both traded claims through the same durable path. The domain's
    // primary instrument is unrelated and has no inventory or trades.
    let mut cfg = config(PRODUCT, "pm.primary");
    cfg.base = asset("pm.primary");
    cfg.quote = asset("pUSD");
    cfg.descriptor.venue = VenueId::new("polymarket").unwrap();
    cfg.descriptor.mode = Mode::LiveControlled;
    cfg.descriptor.settlement_assets = vec![cfg.base.clone(), cfg.quote.clone(), asset("POL")];
    let mut venue = SimVenueState::new(
        cfg.descriptor.venue.clone(),
        cfg.descriptor.account.clone(),
        id(YES),
        asset(YES),
        cfg.quote.clone(),
        cash("10"),
        cash("50"),
        FeeSchedule {
            taker_bps: Bps(500),
        },
    );
    venue
        .ledger
        .install_unallocated(&asset(NO), cash("5"))
        .unwrap();
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    for (code, amount) in [("pUSD", "20"), ("POL", "1")] {
        f.core.install_balance(&asset(code), cash(amount)).unwrap();
        f.core
            .allocate(&f.strategy, &asset(code), cash(amount))
            .unwrap();
    }
    (f, venue)
}

fn register(f: &mut Fixture) {
    let market = Json::object()
        .set("condition_id", Json::str(format!("0x{:064x}", 7)))
        .set(
            "tokens",
            Json::array(vec![Json::str("701"), Json::str("702")]),
        );
    for (name, token) in [(YES, "701"), (NO, "702")] {
        let spec = Json::object()
            .set("market", market.clone())
            .set("asset_id", Json::str(token))
            .set("tick_size", Json::str("0.01"))
            .set("fee_upper_bps", Json::int(500));
        assert!(f
            .core
            .register_personal_market(&id(name), &spec, &f.logical, &f.mono)
            .unwrap());
    }
    let duplicate = f.core.personal_markets()[&id(YES)].clone();
    assert!(f
        .core
        .register_personal_market(&id("pm.alias"), &duplicate, &f.logical, &f.mono)
        .is_err());
}

// Keep the counterparty's quote pool and trade sequence across both books.
// Use its actual fill quantities, fees and consideration. Only the identity
// fields are encoded as synthetic Polygon order hashes and log positions.
fn trade(f: &mut Fixture, venue: &mut SimVenueState, slot: u32) {
    let (name, side, limit, total, price, shares, gross, fee, release) = match slot {
        1 => (
            YES,
            Side::Buy,
            "0.5",
            "4.2",
            "0.4",
            "10",
            "4",
            "0.12",
            "0.08",
        ),
        2 => (
            NO,
            Side::Buy,
            "0.6",
            "3.15",
            "0.6",
            "5",
            "3",
            "0.06",
            "0.09",
        ),
        3 => (YES, Side::Sell, "0.7", "0", "0.75", "4", "3", "0.0375", "2"),
        _ => unreachable!(),
    };
    f.logical.ticks_ns += 1;
    venue.instrument = id(name);
    venue.base = asset(name);
    let depth = vec![level(price, shares)];
    let (bids, asks) = if side == Side::Buy {
        (vec![], depth)
    } else {
        (depth, vec![])
    };
    venue.apply_market(bids, asks, None).unwrap();
    let mut p = make_proposal(f, &f.strategy, slot, side, limit, "6", PRODUCT, name);
    p.trigger_key.mode = Mode::LiveControlled;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    let limit = Price::parse(limit).unwrap();
    p.actions = vec![if side == Side::Buy {
        Action::BuyFakBudget {
            venue: venue.venue.clone(),
            instrument: id(name),
            product: PRODUCT,
            price: limit,
            total: cash(total),
        }
    } else {
        Action::PlaceIoc {
            venue: venue.venue.clone(),
            instrument: id(name),
            product: PRODUCT,
            side,
            price: limit,
            qty: Qty::parse("6").unwrap(),
        }
    }];
    let admission = f
        .core
        .admit_decision(&p, &f.logical, &f.mono, Some(limit))
        .unwrap();
    assert_eq!(admission.submission_refs().len(), 1, "{admission:?}");
    let order = &admission.submission_refs()[0];
    if side == Side::Buy {
        assert_eq!(order.reserved_cash, cash(total));
        assert_eq!(order.buy_budget.unwrap().max_principal, cash(gross));
        assert_eq!(order.qty, Qty::ZERO);
    } else {
        assert_eq!(order.reserved_qty, Qty::parse("6").unwrap());
        assert!(order.buy_budget.is_none());
    }
    let start = transport_start(f, order, "synthetic", u64::from(slot));
    f.core
        .install_transport_fact(&start, &f.logical, &f.mono)
        .unwrap();
    let mut reports = venue
        .submit_for_product(
            order.product,
            &order.client_order_id,
            order.side,
            order.price,
            order.qty,
            order.buy_budget,
            f.logical.clone(),
        )
        .unwrap();
    let kinds: Vec<_> = reports.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        if side == Side::Buy {
            vec![K::Accepted, K::Filled]
        } else {
            vec![K::Accepted, K::PartiallyFilled, K::Canceled]
        }
    );
    assert_eq!(reports[1].price, Price::parse(price).unwrap());
    assert_eq!(reports[1].qty, Qty::parse(shares).unwrap());
    assert_eq!(reports[1].gross_quote, Some(cash(gross)));
    assert_eq!(reports[1].fee_asset, asset("pUSD"));
    assert_eq!(reports[1].fee, cash(fee));
    for report in &mut reports {
        report.venue_order_id = format!("0x{:064x}", 100 + slot);
        if report.native_trade_id.is_some() {
            report.native_trade_id = Some(format!("137:0x{slot:064x}:0"));
            report.claim_position = Some(ClaimPosition {
                height: u64::from(slot),
                log_index: 0,
                block_hash: Digest::of(&slot.to_be_bytes()),
            });
        }
        f.core.apply_report(report, &f.logical, &f.mono).unwrap();
    }
    let settled = f.core.order(&order.logical_order_id).unwrap();
    assert!(!settled.is_open());
    assert_eq!(settled.filled_qty, cash(shares));
    assert_eq!(settled.released, cash(release));
    assert_eq!(settled.fees, cash(fee));
    assert_eq!(settled.reserved_cash, Cash::ZERO);
    assert_eq!(settled.reserved_qty, Cash::ZERO);
}

fn balance(core: &EconomicCore, name: &str, free: &str, reserved: &str) {
    let actual = core
        .ledger()
        .strategy(&strategy("s1"))
        .unwrap()
        .assets
        .balance(&asset(name));
    assert_eq!(
        actual,
        Balance {
            free: cash(free),
            reserved: cash(reserved),
            settlement_due: Cash::ZERO
        },
        "{name}"
    );
}

fn leg(name: &str, shares: &str) -> Json {
    let owner = Json::object()
        .set("strategy", Json::str("s1"))
        .set("shares", Json::str(shares));
    Json::object()
        .set("instrument", Json::str(name))
        .set("owners", Json::array(vec![owner]))
}

fn burn(name: &str, shares: &str, proceeds: &str, fee_asset: &str, fee: &str) -> Json {
    leg(name, shares)
        .set("burned_shares", Json::str(shares))
        .set("collateral_asset", Json::str("pUSD"))
        .set("received", Json::str(proceeds))
        .set("fee_asset", Json::str(fee_asset))
        .set("fee", Json::str(fee))
}

// Cross the public Journal codec at each interruption, without a database or a writer.
fn journal(core: &mut EconomicCore) -> Vec<DomainEvent> {
    core.drain_events()
        .into_iter()
        .map(|event| {
            let wire = event.to_json().canonical_string();
            DomainEvent::from_json(&Json::parse(&wire).unwrap()).unwrap()
        })
        .collect()
}

fn pending(core: &EconomicCore, hold: Digest) {
    assert!(core.only_pending_redemption(hold));
    assert!(!core.completed_prediction_redemption(hold));
    balance(core, YES, "0", "6");
    balance(core, NO, "0", "5");
    balance(core, "pUSD", "15.7825", "0");
    balance(core, "POL", "1", "0");
    let markets = core.personal_markets();
    assert_eq!(
        markets[&id(YES)].get("market"),
        markets[&id(NO)].get("market")
    );
    for (name, token, qty) in [(YES, "701", "6"), (NO, "702", "5")] {
        assert_eq!(markets[&id(name)].str_field("asset_id"), Ok(token));
        assert_eq!(
            core.ledger()
                .strategy(&strategy("s1"))
                .unwrap()
                .lot_qty(&asset(name))
                .unwrap(),
            cash(qty)
        );
    }
    let partial = core.realized_performance(&strategy("s1")).unwrap();
    // 4 x (0.75 - 0.4) less the sold fraction of the entry fee and the exit fee.
    assert_eq!(partial.str_field("gross_realized_pnl"), Ok("1.4"));
    assert_eq!(partial.str_field("realized_buy_fees"), Ok("0.048"));
    assert_eq!(partial.str_field("realized_sell_fees"), Ok("0.0375"));
    assert_eq!(partial.str_field("net_realized_pnl"), Ok("1.3145"));
}

fn settled(core: &EconomicCore, hold: Digest, gas: bool) {
    assert!(core.completed_prediction_redemption(hold));
    assert!(!core.has_pending_prediction_redemptions());
    assert!(!core.has_unresolved_settlement());
    let owner = strategy("s1");
    let book = core.ledger().strategy(&owner).unwrap();
    assert!(book.lots.is_empty());
    for name in [YES, NO] {
        balance(core, name, "0", "0");
        assert_eq!(
            core.strategy_position(&owner, &id(name)).unwrap().0,
            Cash::ZERO
        );
    }
    let result = core.realized_performance(&owner).unwrap();
    // 3 from the sale + 6 from the winning burn + 0 from the losing burn - 7 cost.
    assert_eq!(result.str_field("gross_realized_pnl"), Ok("2"));
    assert_eq!(result.str_field("realized_buy_fees"), Ok("0.18"));
    if gas {
        balance(core, "pUSD", "21.7825", "0");
        balance(core, "POL", "0.975", "0");
        assert_eq!(book.fees_paid, cash("0.2175"));
        assert_eq!(book.non_quote_fees[&asset("POL")], cash("0.025"));
        assert_eq!(result.str_field("realized_pnl_status"), Ok("PARTIAL"));
        assert_eq!(result.get("net_realized_pnl"), Some(&Json::Null));
        assert!(result
            .config_array("unavailable_reasons")
            .unwrap()
            .unwrap()
            .contains(&Json::str("UNVALUED_REALIZED_FEE_ASSET")));
    } else {
        balance(core, "pUSD", "21.7575", "0");
        balance(core, "POL", "1", "0");
        assert!(book.non_quote_fees.is_empty());
        assert_eq!(book.fees_paid, cash("0.2425"));
        assert_eq!(result.str_field("closed_entry_cost"), Ok("7"));
        assert_eq!(result.str_field("realized_pnl_status"), Ok("VALUED"));
        assert_eq!(result.str_field("realized_fees"), Ok("0.2425"));
        assert_eq!(result.str_field("net_realized_pnl"), Ok("1.7575"));
    }
}

#[test]
fn funded_binary_claims_partial_sale_and_atomic_final_burn_survive_replay() {
    let (mut f, mut venue) = setup();
    f.core.drain_events();
    let opening = f.core.to_state_json();
    register(&mut f);
    trade(&mut f, &mut venue, 1);
    balance(&f.core, YES, "10", "0");
    balance(&f.core, "pUSD", "15.88", "0");
    trade(&mut f, &mut venue, 2);
    balance(&f.core, NO, "5", "0");
    balance(&f.core, "pUSD", "12.82", "0");
    trade(&mut f, &mut venue, 3);
    balance(&f.core, YES, "6", "0");
    balance(&f.core, NO, "5", "0");
    balance(&f.core, "pUSD", "15.7825", "0");
    assert_eq!(venue.trades.len(), 3);
    assert_eq!(venue.ledger.unallocated(&asset(YES)), cash("4"));
    assert_eq!(venue.ledger.unallocated(&asset(NO)), Cash::ZERO);
    assert_eq!(venue.ledger.unallocated(&asset("pUSD")), cash("54.2175"));

    let plan = Json::object()
        .set("wallet", Json::str(WALLET))
        .set("legs", Json::array(vec![leg(YES, "6"), leg(NO, "5")]));
    let hold = f
        .core
        .reserve_prediction_redemption(&plan, &f.logical, &f.mono)
        .unwrap();
    let prefix = journal(&mut f.core);
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&prefix).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    pending(&replay, hold);
    let checkpoint = f.core.to_state_json();

    // Two alternative finalized facts for the same pre-confirmation checkpoint.
    // Neither a hold nor a proposed payout with no transaction can create cash.
    for fee_asset in ["POL", "pUSD"] {
        let mut core = EconomicCore::from_state_json(&checkpoint).unwrap();
        let winner = burn(YES, "6", "6", fee_asset, "0.025");
        let loser = burn(NO, "5", "0", fee_asset, "0");
        let proposed = Json::object()
            .set("wallet", Json::str(WALLET))
            .set("reservation", Json::str(hold.hex()))
            .set("legs", Json::array(vec![winner.clone(), loser.clone()]));
        let final_fact = proposed
            .clone()
            .set("transaction_id", Json::str("a".repeat(64)));
        let wrong_burn = final_fact.clone().set(
            "legs",
            Json::array(vec![winner, loser.set("burned_shares", Json::str("4"))]),
        );
        for invalid in [&proposed, &wrong_burn] {
            assert!(core
                .apply_finalized_prediction_redemption(invalid, &f.logical, &f.mono)
                .is_err());
            assert_eq!(core.semantic_digest(), replay.semantic_digest());
            assert!(core.drain_events().is_empty());
            pending(&core, hold);
        }
        assert!(core
            .apply_finalized_prediction_redemption(&final_fact, &f.logical, &f.mono)
            .unwrap());
        let suffix = journal(&mut core);
        assert_eq!(suffix.len(), 1);
        assert_eq!(suffix[0].payload.get("fact"), Some(&final_fact));
        let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
        recovered.replay_events(&prefix).unwrap();
        recovered.replay_events(&suffix).unwrap();
        let mut resumed = EconomicCore::from_state_json(&checkpoint).unwrap();
        resumed.replay_events(&suffix).unwrap();
        let compact =
            EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
        let expected = core.semantic_digest();
        for mut reader in [core, recovered, resumed, compact] {
            assert_eq!(reader.semantic_digest(), expected);
            settled(&reader, hold, fee_asset == "POL");
            assert!(!reader
                .apply_finalized_prediction_redemption(&final_fact, &f.logical, &f.mono)
                .unwrap());
            assert!(reader
                .reserve_prediction_redemption(&plan, &f.logical, &f.mono)
                .is_err());
            assert_eq!(reader.semantic_digest(), expected);
        }
    }
}

fn invalid_snapshot(body: Json, expected: &str) {
    let digest = Digest::of_json(&body);
    let err = EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex())))
        .err()
        .expect("conflicting redemption history");
    assert!(err.to_string().contains(expected), "{err}");
}

#[test]
fn stopped_binary_claim_accepts_prior_burn_but_cannot_reopen_a_completed_hold() {
    use myrmeon_core::time::TimelineId;

    let (mut f, mut venue) = setup();
    register(&mut f);
    for slot in 1..=3 {
        trade(&mut f, &mut venue, slot);
    }
    f.core.drain_events();
    let opening = f.core.to_state_json();
    let plan = Json::object()
        .set("wallet", Json::str(WALLET))
        .set("legs", Json::array(vec![leg(YES, "6"), leg(NO, "5")]));
    let hold = f.core.reserve_prediction_redemption(&plan, &f.logical, &f.mono).unwrap();
    let reserve = journal(&mut f.core).remove(0);
    let pending_body = f.core.semantic_snapshot();
    f.core.stop("operator", &f.logical, &f.mono).unwrap();
    let stop = journal(&mut f.core).remove(0);
    let stopped = f.core.to_state_json();
    let mut recovered = EconomicCore::from_state_json(&stopped).unwrap();
    pending(&recovered, hold);
    let fact = Json::object()
        .set("wallet", Json::str(WALLET))
        .set("reservation", Json::str(hold.hex()))
        .set("transaction_id", Json::str("a".repeat(64)))
        .set("legs", Json::array(vec![
            burn(YES, "6", "6", "POL", "0.025"),
            burn(NO, "5", "0", "POL", "0"),
        ]));
    assert!(f.core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
    let final_event = journal(&mut f.core).remove(0);

    let mut wrong = final_event.clone();
    wrong.logical_time.timeline_id = TimelineId::new("other").unwrap();
    wrong.event_id = wrong.compute_event_id();
    let err = recovered.replay_event(&wrong).unwrap_err();
    assert!(err.to_string().contains("redemption timeline mismatch"), "{err}");
    assert_eq!(recovered.to_state_json(), stopped);
    pending(&recovered, hold);
    recovered.replay_event(&final_event).unwrap();
    assert!(recovered.is_stopped());
    settled(&recovered, hold, true);
    assert_eq!(recovered.to_state_json(), f.core.to_state_json());

    let mut full = EconomicCore::from_state_json(&opening).unwrap();
    full.replay_batch_atomic(&[&reserve, &stop, &final_event]).unwrap();
    assert_eq!(full.to_state_json(), f.core.to_state_json());
    let mut premature = EconomicCore::from_state_json(&opening).unwrap();
    premature.stop("operator", &f.logical, &f.mono).unwrap();
    let before = premature.to_state_json();
    let mut late = reserve.clone();
    late.sequence += 1;
    late.event_id = late.compute_event_id();
    let err = premature.replay_event(&late).unwrap_err();
    assert!(err.to_string().contains("redemption lane is stopped"), "{err}");
    assert_eq!(premature.to_state_json(), before);

    let snapshot = full.semantic_snapshot();
    let rows = snapshot.get("applied_redemptions").unwrap().as_array().unwrap();
    let marker = rows.iter().find(|r| r.get("settlement_fact") == Some(&Json::Null)).unwrap();
    let payout = rows.iter().find(|r| r.get("settlement_fact") == Some(&fact)).unwrap();
    let mismatch = marker.clone().set("digest", Json::str(hold.hex()));
    for changed in [vec![payout.clone()], vec![payout.clone(), mismatch]] {
        invalid_snapshot(snapshot.clone().set("applied_redemptions", Json::array(changed)),
            "redemption completion marker mismatch");
    }
    invalid_snapshot(pending_body.set("applied_redemptions", Json::array(vec![marker.clone()])),
        "completed redemption still pending");

    // Without an operator STOP the completed plan itself must still prohibit a fresh hold.
    let mut running = EconomicCore::from_state_json(&opening).unwrap();
    running.replay_event(&reserve).unwrap();
    running.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap();
    let before = running.to_state_json();
    let mut repeated = reserve.clone();
    repeated.sequence = running.seq() + 1;
    repeated.event_id = repeated.compute_event_id();
    let replay_err = running.replay_event(&repeated).unwrap_err();
    let direct_err = running.reserve_prediction_redemption(&plan, &f.logical, &f.mono).unwrap_err();
    assert_eq!(replay_err, direct_err);
    assert!(replay_err.to_string().contains(&hold.hex()));
    assert_eq!(running.to_state_json(), before);
}
