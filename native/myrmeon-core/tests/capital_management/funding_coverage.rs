//! Perpetual account history and attribution across independent restarts.
use super::*;
use myrmeon_core::{event::DomainEvent, ids::Mode};

pub(super) fn verify_missing_payment(f: &Fixture, full: &Json) {
    let opening = f.core.to_state_json();
    let mut live = EconomicCore::from_state_json(&opening).unwrap();
    let owner = strategy("A");
    let missing = full.clone().set("settlements", Json::array(vec![]));
    let mut journal = vec![];
    for (report, pending, paid, total) in [
        (&missing, true, "0", "10023"),
        (full, false, "-3", "10020"),
        (&missing, true, "-3", "10020"),
        (full, false, "-3", "10020"),
    ] {
        let issues = live
            .reconcile_account_witness(report, &f.logical, &f.mono)
            .unwrap();
        assert_eq!(!issues.is_empty(), pending);
        journal.extend(live.drain_events());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&journal).unwrap();
        live = EconomicCore::from_state_json(&live.to_state_json()).unwrap();
        assert_eq!(live.to_state_json(), replay.to_state_json());
        for core in [&live, &replay] {
            assert_eq!(core.ledger().total(&asset("USDT")).unwrap(), cash(total));
            let performance = core.realized_performance(&owner).unwrap();
            assert_eq!(performance.str_field("gross_realized_pnl"), Ok("24"));
            assert_eq!(performance.str_field("realized_fees"), Ok("1"));
            assert_eq!(performance.str_field("funding_cashflow"), Ok(paid));
            assert_eq!(
                performance.str_field("realized_pnl_status"),
                Ok(if pending { "PARTIAL" } else { "VALUED" })
            );
            let capital = core.capital_book_view(&owner, &BTreeMap::new()).unwrap();
            for (view, field) in [
                (&performance, "net_realized_pnl"),
                (&capital, "net_realized_profit"),
            ] {
                if pending {
                    assert!(
                        view.get(field).is_none_or(|v| v == &Json::Null),
                        "{field} {:?}",
                        view.get(field)
                    );
                } else {
                    assert_eq!(view.str_field(field), Ok("20"));
                }
            }
        }
    }
    println!("USDT 24 gross, 1 fees, -3 funding. Net unavailable, 20, unavailable, 20 with identical full and checkpoint results");
}

fn replace_rows(mut event: DomainEvent, entries: Vec<Json>, legacy: bool) -> DomainEvent {
    event.payload = event.payload.set("rows", Json::array(entries));
    if legacy {
        let Json::Object(fields) = &mut event.payload else {
            unreachable!()
        };
        fields.remove("funding_coverage");
    }
    event.payload_digest = Digest::of_json(&event.payload);
    event.event_id = event.compute_event_id();
    event
}

#[test]
fn native_overlap_requires_the_original_payments_even_when_the_wallet_is_unchanged() {
    let mut f = perp_core();
    let mut config = f.core.config().clone();
    config.descriptor.mode = Mode::LiveControlled;
    let primary = config.descriptor.instrument.clone();
    let other = InstrumentId::new("ETHUSDT").unwrap();
    f.core = EconomicCore::new(config, f.timeline.clone()).unwrap();
    f.core
        .bind_perp_books(vec![
            (primary.clone(), asset("BTC"), strategy("A")),
            (other.clone(), asset("ETH"), strategy("B")),
        ])
        .unwrap();
    f.core.install_balance(&asset("USDT"), cash("500")).unwrap();
    committed(
        &mut f,
        grant("100", true, None)
            .set("account_liability", Json::str("FULL_USD_M_WALLET"))
            .set(
                "instruments",
                Json::array(vec![Json::str(primary.as_str()), Json::str(other.as_str())]),
            ),
    );
    committed(&mut f, allocate("margin-a", "A", "50", "main-task"));
    committed(&mut f, allocate("margin-b", "B", "50", "main-task"));
    let opening = f.core.to_state_json();
    f.core.drain_events();
    let account = f.core.config().descriptor.account.as_str().to_string();
    let fact = |i: &InstrumentId, id: &str, amount: &str| {
        Json::object()
            .set("kind", Json::str("FUNDING"))
            .set("instrument", Json::str(i.as_str()))
            .set("id", Json::str(id))
            .set("amount", Json::str(amount))
            .set("asset", Json::str("USDT"))
            .set("at_ns", Json::int(150_000_000))
    };
    let a = fact(&primary, "11", "2");
    let b = fact(&other, "12", "-2");
    let c = fact(&primary, "13", "2");
    let d = fact(&other, "14", "-2");
    let expected = |f: &Fixture, av: &str, bv: &str| {
        for (key, amount) in [("A", av), ("B", bv)] {
            assert_eq!(
                f.core
                    .ledger()
                    .strategy(&strategy(key))
                    .unwrap()
                    .assets
                    .balance(&asset("USDT"))
                    .free,
                cash(amount)
            );
        }
        assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), cash("500"));
    };
    let window = |f: &mut Fixture, through: u64, facts: Vec<Json>| {
        let (from, _) = f.core.usdm_funding_window(through).unwrap();
        let doc = Json::object()
            .set("from_ms", Json::int(from as i64))
            .set("through_ms", Json::int(through as i64))
            .set("account", Json::str(&account))
            .set("instrument", Json::str(primary.as_str()))
            .set("asset", Json::str("USDT"))
            .set("wallet", Json::str("500"))
            .set("venue_flat", Json::Bool(true))
            .set("rows", Json::array(facts));
        f.core.observe_usdm_funding_window(
            f.core.usdm_funding_economic_sequence(),
            doc,
            &f.logical,
            &f.mono,
        )
    };
    // The general wallet observer can be the first source of the same
    // settlement keys. Its original provenance must survive native confirmation.
    let mut mixed = perp_core();
    mixed.core = EconomicCore::from_state_json(&opening).unwrap();
    let descriptor = &mixed.core.config().descriptor;
    let at = Json::int(200_000_000);
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(descriptor.risk_domain.as_str()))
        .set("account", Json::str(&account))
        .set("venue", Json::str(descriptor.venue.as_str()))
        .set("product", Json::str(descriptor.product.as_str()))
        .set("cutoff_ns", at.clone())
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", at)
                .set("complete", Json::Bool(true)),
        )
        .set(
            "balances",
            Json::array(
                [("BTC", "0"), ("USDT", "500"), ("ETH", "0")]
                    .into_iter()
                    .map(|(name, value)| {
                        Json::object()
                            .set("asset", Json::str(name))
                            .set("free", Json::str(value))
                            .set("locked", Json::str("0"))
                    })
                    .collect(),
            ),
        )
        .set(
            "positions",
            Json::array(
                [&primary, &other]
                    .into_iter()
                    .map(|i| {
                        Json::object()
                            .set("instrument", Json::str(i.as_str()))
                            .set("qty", Json::str("0"))
                            .set("margin", Json::str("0"))
                    })
                    .collect(),
            ),
        )
        .set("settlements", Json::array(vec![a.clone(), b.clone()]));
    // Wallet provenance text alone cannot assert a strategy label. A wallet
    // can report the same origin as the native reader before the first poll.
    let source_page = statement.clone().set("settlements", Json::array(vec![
        a.clone().set("source", Json::str("binance-usdm-income")),
        b.clone().set("source", Json::str("binance-usdm-income")),
    ]));
    let mut source_first = perp_core();
    source_first.core = EconomicCore::from_state_json(&opening).unwrap();
    for _ in 0..2 {
        assert!(source_first.core.reconcile_account_witness(&source_page, &source_first.logical, &source_first.mono).unwrap().is_empty());
        source_first.core = EconomicCore::from_state_json(&source_first.core.to_state_json()).unwrap();
        expected(&source_first, "52", "48");
    }
    window(&mut source_first, 200, vec![a.clone(), b.clone()]).unwrap();
    expected(&source_first, "52", "48");
    let issues = mixed
        .core
        .reconcile_account_witness(&statement, &mixed.logical, &mixed.mono)
        .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    expected(&mixed, "52", "48");
    assert!(window(&mut mixed, 200, vec![c.clone(), d.clone()]).is_err());
    window(&mut mixed, 200, vec![a.clone(), b.clone()]).unwrap();
    let mixed_cut = mixed.core.to_state_json();
    mixed.core = EconomicCore::from_state_json(&mixed_cut).unwrap();
    assert!(window(&mut mixed, 201, vec![c.clone(), d.clone()]).is_err());
    assert_eq!(mixed.core.to_state_json(), mixed_cut);
    expected(&mixed, "52", "48");
    window(
        &mut mixed,
        201,
        vec![a.clone(), b.clone(), c.clone(), d.clone()],
    )
    .unwrap();
    expected(&mixed, "54", "46");
    window(&mut f, 200, vec![a.clone(), b.clone()]).unwrap();
    expected(&f, "52", "48");
    let first = f.core.drain_events();
    assert_eq!(first.len(), 1);
    let saved = f.core.to_state_json();
    // The reverse direction matters too. A wallet which claims full history
    // cannot drop the two offsetting payments already posted by native income.
    for (label, entries) in [
        ("empty", vec![]),
        ("replaced", vec![c.clone(), d.clone()]),
        ("partial", vec![a.clone(), c.clone(), d.clone()]),
        ("leading zeros", vec![a.clone(), b.clone(), a.clone().set("id", Json::str("011")), b.clone().set("id", Json::str("012"))]),
        ("bad new owner", vec![a.clone(), b.clone(), c.clone(), d.clone().set("strategy", Json::str("A"))]),
        ("bad new time", vec![a.clone(), b.clone(), c.clone(), d.clone().set("at_ns", Json::int(150_000_001))]),
        ("wallet mismatch", vec![a.clone(), b.clone(), c.clone()]),
        ("owner", vec![a.clone().set("strategy", Json::str("B")), b.clone(), c.clone(), d.clone()]),
        ("conflict", vec![a.clone(), b.clone(), b.clone().set("amount", Json::str("-3")), c.clone(), d.clone()]),
    ] {
        let mut test = perp_core();
        test.core = EconomicCore::from_state_json(&saved).unwrap();
        let observed = statement.clone().set("settlements", Json::array(entries));
        let errors = test.core.reconcile_account_witness(&observed, &test.logical, &test.mono).unwrap();
        assert!(!errors.is_empty(), "{label}");
        expected(&test, "52", "48");
        let mut journal = test.core.drain_events();
        assert_eq!(journal.len(), 1, "{label}");
        assert_eq!(journal[0].payload.str_field("disposition"), Ok("ACCOUNT_DIFFERENCES"));
        test.core = EconomicCore::from_state_json(&test.core.to_state_json()).unwrap();
        window(&mut test, 201, vec![a.clone(), b.clone()]).unwrap();
        assert!(!test.core.usdm_profit_funding_ready(test.core.seq(), 201), "{label}");
        for name in ["A", "B"] {
            let view = test.core.realized_performance(&strategy(name)).unwrap();
            assert_eq!(view.str_field("realized_pnl_status"), Ok("PARTIAL"));
            assert!(view.get("net_realized_pnl").is_none_or(|n| n == &Json::Null));
        }
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&first).unwrap();
        journal.extend(test.core.drain_events());
        replay.replay_events(&journal).unwrap();
        assert_eq!(replay.to_state_json(), test.core.to_state_json(), "{label}");
        let current = statement.clone().set("settlements", Json::array(vec![
            b.clone(), a.clone(), a.clone(), c.clone(), d.clone()
        ]));
        for _ in 0..2 {
            let issues = test.core.reconcile_account_witness(&current, &test.logical, &test.mono).unwrap();
            assert!(issues.is_empty(), "{label} {issues:?}");
            expected(&test, "54", "46");
            replay.replay_events(&test.core.drain_events()).unwrap();
            test.core = EconomicCore::from_state_json(&test.core.to_state_json()).unwrap();
            assert_eq!(replay.to_state_json(), test.core.to_state_json());
        }
        assert!(!test.core.usdm_profit_funding_ready(test.core.seq(), 201));
        window(&mut test, 202, vec![a.clone(), b.clone(), c.clone(), d.clone()]).unwrap();
        assert!(test.core.usdm_profit_funding_ready(test.core.seq(), 202));
    }
    println!("Wallet verification after native payment rejected nine inconsistent pages without a partial posting. Repaired statement and fresh signed window restored readiness once.");
    f.core = EconomicCore::from_state_json(&saved).unwrap();
    for missing in [
        vec![],
        vec![c.clone(), d.clone()],
        vec![a.clone(), d.clone()],
        vec![a.clone().set("strategy", Json::Null), b.clone()],
        vec![a.clone().set("id", Json::str("011")), b.clone()],
        vec![a.clone(), b.clone().set("amount", Json::str("-3"))],
    ] {
        assert!(window(&mut f, 201, missing).is_err());
        assert_eq!(f.core.to_state_json(), saved);
        assert!(f.core.drain_events().is_empty());
        expected(&f, "52", "48");
    }
    let full = vec![a.clone(), b.clone(), c.clone(), d.clone()];
    window(&mut f, 201, full.clone()).unwrap();
    let mut second = f.core.drain_events();
    assert_eq!(second.len(), 1);
    let second = second.remove(0);
    expected(&f, "54", "46");
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&first).unwrap();
    assert!(replay
        .replay_event(&replace_rows(
            second.clone(),
            vec![c.clone(), d.clone()],
            false
        ))
        .is_err());
    let mut replay = EconomicCore::from_state_json(&saved).unwrap();
    replay.replay_event(&second).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
    // A legacy journal has no overlap marker. Preserve its already recorded economics.
    let mut legacy = EconomicCore::from_state_json(&opening).unwrap();
    legacy
        .replay_event(&replace_rows(first[0].clone(), vec![a, b], true))
        .unwrap();
    assert_eq!(legacy.ledger().total(&asset("USDT")).unwrap(), cash("500"));
    assert_eq!(
        legacy
            .ledger()
            .strategy(&strategy("A"))
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .free,
        cash("52")
    );
    // The lower boundary is inclusive. Once the next start moves past 150 ms
    // the old IDs are no longer required and an empty window is legitimate.
    let overlap = 48 * 60 * 60 * 1000;
    window(&mut f, overlap + 150, full.clone()).unwrap();
    assert_eq!(f.core.usdm_funding_window(overlap + 151).unwrap().0, 150);
    assert!(window(&mut f, overlap + 151, vec![]).is_err());
    window(&mut f, overlap + 151, full).unwrap();
    window(&mut f, overlap + 152, vec![]).unwrap();
    expected(&f, "54", "46");
    println!("USD-M retained 52/48 on dropped or replaced history, 54/46 only with both new and original IDs");
}
