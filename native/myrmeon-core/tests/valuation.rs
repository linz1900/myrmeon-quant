use myrmeon_core::ids::{AccountId, AssetId};
use myrmeon_core::valuation::{value, Book, Direction, Omission, Quote};
use myrmeon_core::{Cash, EconError, Price, StrategyId, VenueId};

fn asset(id: &str) -> AssetId {
    AssetId::new(id).unwrap()
}

fn cash(amount: &str) -> Cash {
    Cash::parse(amount).unwrap()
}

fn book(venue: &str, account: &str, owner: &str, exposures: &[(&str, &str)]) -> Book {
    Book {
        venue: VenueId::new(venue).unwrap(),
        account: AccountId::new(account).unwrap(),
        strategy: StrategyId::new(owner).unwrap(),
        as_of_ns: 100,
        exposures: exposures
            .iter()
            .map(|(id, n)| (asset(id), cash(n)))
            .collect(),
    }
}

fn mark(base: &str, quote: &str, price: &str) -> Quote {
    Quote {
        base: asset(base),
        quote: asset(quote),
        rate: Price::parse(price).unwrap(),
        source: format!("synthetic/{base}/{quote}/revision-1"),
        observed_ns: 90,
        available_ns: 100,
        max_age_ns: 10,
    }
}

#[test]
fn disjoint_books_reconcile_in_native_and_report_units() {
    let mut books = [
        book("desk", "one", "alpha", &[("EUR", "10"), ("USD", "17.30")]),
        book("desk", "one", "beta", &[("EUR", "-2"), ("USD", "4")]),
        book("desk", "two", "alpha", &[("AAPL", "2"), ("USD", "-80.01")]),
        book("fund", "one", "alpha", &[("SPY", "1"), ("USD", "0.33")]),
    ];
    let mut rates = [
        mark("EUR", "USD", "1.125"),
        mark("AAPL", "USD", "40.01"),
        mark("SPY", "USD", "42"),
    ];
    let usd = asset("USD");
    let report = value(&usd, 100, &books, &rates).unwrap();
    let first = &books[0];
    let one = (first.venue.clone(), first.account.clone());
    assert_eq!(report.currency, usd);
    assert_eq!(report.cutoff_ns, 100);
    assert_eq!(report.lines.len(), 8);
    assert_eq!(report.by_book.len(), 4);
    assert_eq!(report.by_account.len(), 3);
    assert_eq!(report.by_account[&one].total(), Some(cash("30.30")));
    assert_eq!(report.by_account[&one].native[&asset("EUR")], cash("8"));
    assert_eq!(report.by_venue[&first.venue].total(), Some(cash("30.31")));
    assert_eq!(
        report.by_strategy[&first.strategy].total(),
        Some(cash("70.89"))
    );
    assert_eq!(
        report.by_strategy[&books[1].strategy].total(),
        Some(cash("1.75"))
    );
    assert_eq!(report.portfolio.native[&usd], cash("-58.38"));
    assert_eq!(report.portfolio.total(), Some(cash("72.64")));
    assert_eq!(report.marks[&asset("EUR")].quote, rates[0]);
    assert_eq!(report.marks[&asset("EUR")].direction, Direction::Direct);
    books[0].exposures.reverse();
    books.reverse();
    rates.reverse();
    assert_eq!(report, value(&usd, 100, &books, &rates).unwrap());
}

#[test]
fn rounds_once_per_book_and_never_pre_rounds_an_inverse_rate() {
    let books = [
        book(
            "desk",
            "one",
            "alpha",
            &[("EUR", "0.00000001"), ("JPY", "3")],
        ),
        book(
            "desk",
            "one",
            "beta",
            &[("EUR", "-0.00000001"), ("JPY", "-1")],
        ),
        book("desk", "one", "gamma", &[("JPY", "1")]),
    ];
    let rates = [mark("EUR", "USD", "1.5"), mark("USD", "JPY", "3")];
    let report = value(&asset("USD"), 100, &books, &rates).unwrap();
    assert_eq!(report.marks[&asset("JPY")].direction, Direction::Inverse);
    let values: Vec<_> = report
        .lines
        .iter()
        .map(|l| l.value.unwrap().raw())
        .collect();
    assert_eq!(values, [1, 100_000_000, -2, -33_333_334, 33_333_333]);
    assert_eq!(report.portfolio.total(), Some(cash("0.99999998")));
    assert_eq!(
        report.by_account.values().next().unwrap(),
        &report.portfolio
    );
    assert_eq!(report.portfolio.native[&asset("EUR")], Cash::ZERO);
}

#[test]
fn omissions_propagate_before_netting_and_leave_covered_books_complete() {
    let books = [
        book(
            "desk",
            "one",
            "alpha",
            &[
                ("EUR", "4"),
                ("USD", "19"),
                ("USDT", "3"),
                ("pUSD", "-7"),
                ("SOL", "0"),
            ],
        ),
        book("desk", "two", "beta", &[("EUR", "-4")]),
        book("fund", "one", "alpha", &[("USD", "2")]),
    ];
    let mut late = mark("USDT", "USD", "0.999");
    late.available_ns = 101;
    let mut stale = mark("EUR", "USD", "1.5");
    stale.observed_ns = 89;
    let report = value(&asset("USD"), 100, &books, &[stale.clone(), late]).unwrap();
    let row = |id: &str| {
        report
            .lines
            .iter()
            .find(|l| l.asset == asset(id))
            .unwrap()
            .value
    };
    assert_eq!(row("EUR"), Err(Omission::Stale));
    assert_eq!(report.marks[&asset("EUR")].quote, stale);
    assert_eq!(row("USDT"), Err(Omission::NotVisible));
    assert!(!report.marks.contains_key(&asset("USDT")));
    assert_eq!(row("pUSD"), Err(Omission::Missing));
    assert_eq!(row("SOL"), Ok(Cash::ZERO));
    assert_eq!(report.portfolio.native[&asset("EUR")], Cash::ZERO);
    assert_eq!(report.portfolio.native[&asset("pUSD")], cash("-7"));
    assert_eq!(report.portfolio.covered, cash("21"));
    assert_eq!(report.portfolio.omitted, 4);
    assert_eq!(report.portfolio.total(), None);
    assert_eq!(report.by_venue[&books[2].venue].total(), Some(cash("2")));
    assert_eq!(report.by_strategy[&books[0].strategy].total(), None);
    assert_eq!(
        report.by_account[&(books[1].venue.clone(), books[1].account.clone())].total(),
        None
    );
}

#[test]
fn visibility_and_age_are_independent_and_inclusive() {
    let mut books = [book("desk", "one", "alpha", &[("EUR", "20")])];
    let mut rates = [mark("EUR", "USD", "1.2")];
    let usd = asset("USD");
    let before = value(&usd, 100, &books, &[]).unwrap();
    assert_eq!(before.portfolio.total(), None);
    assert_eq!(before.lines[0].economic, cash("20"));
    assert_eq!(
        value(&usd, 100, &books, &rates).unwrap().portfolio.total(),
        Some(cash("24"))
    );
    rates[0].observed_ns = 101;
    rates[0].available_ns = 101;
    let future = value(&usd, 100, &books, &rates).unwrap();
    assert!(future.marks.is_empty());
    assert_eq!(future.lines[0].value, Err(Omission::NotVisible));
    rates[0].observed_ns = i64::MIN;
    rates[0].max_age_ns = i64::MAX;
    books[0].as_of_ns = i64::MAX;
    assert_eq!(
        value(&usd, i64::MAX, &books, &rates).unwrap().lines[0].value,
        Err(Omission::Stale)
    );
}

#[test]
fn rejects_ambiguous_scope_instead_of_summing_duplicates() {
    let usd = asset("USD");
    let b = book("desk", "one", "alpha", &[("USD", "1")]);
    assert!(value(&usd, 100, &[], &[]).is_err());
    assert!(value(&usd, 100, &[b.clone(), b.clone()], &[]).is_err());
    assert!(value(&usd, 99, std::slice::from_ref(&b), &[]).is_err());
    assert!(value(&usd, 101, std::slice::from_ref(&b), &[]).is_err());
    let mut repeated = b.clone();
    repeated.exposures.push((usd.clone(), cash("0")));
    assert!(value(&usd, 100, &[repeated], &[]).is_err());
    let mut empty = b;
    empty.exposures.clear();
    assert!(value(&usd, 100, &[empty], &[]).is_err());
}

#[test]
fn rejects_unresolved_pairs_and_malformed_evidence() {
    let b = [book("desk", "one", "alpha", &[("EUR", "1")])];
    let q = mark("EUR", "USD", "2");
    let reject = |qs: &[Quote]| assert!(value(&asset("USD"), 100, &b, qs).is_err());
    reject(&[q.clone(), q.clone()]);
    reject(&[q.clone(), mark("USD", "EUR", "0.5")]);
    reject(&[mark("EUR", "JPY", "1")]);
    reject(&[mark("USD", "USD", "1")]);
    reject(&[mark("EUR", "USD", "0")]);
    reject(&[mark("EUR", "USD", "-1")]);
    reject(&[Quote {
        available_ns: 89,
        ..q.clone()
    }]);
    reject(&[Quote {
        max_age_ns: -1,
        ..q.clone()
    }]);
    for source in ["", " ", "feed\nrevision"] {
        reject(&[Quote {
            source: source.into(),
            ..q.clone()
        }]);
    }
}

#[test]
fn wide_intermediates_are_exact_and_final_overflow_is_an_error() {
    let mut b = book("desk", "one", "alpha", &[("EUR", "1")]);
    let usd = asset("USD");
    for raw in [i128::MIN, i128::MAX] {
        b.exposures[0].1 = Cash::from_raw(raw);
        for rate in [mark("EUR", "USD", "2"), mark("USD", "EUR", "0.5")] {
            assert!(matches!(
                value(&usd, 100, std::slice::from_ref(&b), &[rate]),
                Err(EconError::Overflow(_))
            ));
        }
        for rate in [mark("EUR", "USD", "0.5"), mark("USD", "EUR", "2")] {
            let result = value(&usd, 100, std::slice::from_ref(&b), &[rate]).unwrap();
            assert_eq!(result.portfolio.total(), Some(Cash::from_raw(raw / 2)));
        }
    }
    let extra = book("desk", "one", "beta", &[("EUR", "0.00000001")]);
    assert!(matches!(
        value(&usd, 100, &[b, extra], &[]),
        Err(EconError::Overflow(_))
    ));
}
