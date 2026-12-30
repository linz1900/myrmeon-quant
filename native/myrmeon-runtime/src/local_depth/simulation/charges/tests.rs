use super::*;
use myrmeon_core::strategy::{CmpOp, Rule};

fn request(opaque: bool, both: bool) -> Json {
    let venue = if opaque { "v-8k72" } else { "local-cash" };
    let listing = if opaque { "m-61r3" } else { "asset-171" };
    let program = Program {
        rules: vec![Rule {
            id: "open".into(),
            when: Expr::Compare {
                left: Operand::Position,
                op: CmpOp::Eq,
                right: Operand::Const(0),
            },
            action: RuleAction::BuyIoc {
                cash_bps: 2000,
                price_offset_bps: 0,
            },
        }],
    };
    let actor = |id: &str| {
        Json::object()
            .set("id", Json::str(id))
            .set("allocation", Json::str("400"))
            .set("program", program.to_json())
    };
    let request = Json::parse(r#"{
        "schema":"local-cash-run/3","as_of_ns":34,"mode":"PAPER","run":"cash-quote",
        "wallet":"isolated","capital":"800","max_order_notional":"90","venue_base":"10","venue_quote":"1000",
        "binding":{"schema":"myrmeon-source-binding/1","alias":"btc","venue":"local-cash",
          "product":"SPOT","instrument":"asset-171","channel":"BOOK_SNAPSHOT","schema_version":"local-depth/1",
          "required_fields":["bids","asks"],"required_depth":1,"freshness_ns":5,"authorized_scope":"local:simulation"}
    }"#).unwrap();
    let binding = field(&request, "binding")
        .unwrap()
        .clone()
        .set("venue", Json::str(venue))
        .set("instrument", Json::str(listing));
    let mut listings = Json::parse(include_str!(
        "../../../../../myrmeon-core/tests/fixtures/local-listings.json"
    ))
    .unwrap()
    .as_array()
    .unwrap()
    .clone();
    if opaque {
        listings.push(
            listings[0]
                .clone()
                .set("venue", Json::str(venue))
                .set("listing", Json::str(listing))
                .set("base", Json::str("JADE"))
                .set("quote", Json::str("OCHRE"))
                .set("settlement", Json::str("OCHRE"))
                .set("tick", Json::str("0.0625"))
                .set("step", Json::str("0.125"))
                .set("min_qty", Json::str("0.125"))
                .set("fee_bps", Json::int(37)),
        );
    }
    let level = |price: &str| {
        Json::array(vec![Json::object()
            .set("price", Json::str(price))
            .set("qty", Json::str("3"))])
    };
    let rows = Json::parse(include_str!("../../../../tests/fixtures/local-depth.json"))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.clone()
                .set("venue", Json::str(venue))
                .set("asks", level(if opaque { "64" } else { "100" }))
                .set("bids", level(if opaque { "63.9375" } else { "99" }))
        })
        .collect();
    let request = request
        .set("binding", binding)
        .set("rows", Json::array(rows))
        .set("listings", Json::array(listings))
        .set("strategies", Json::array(vec![actor("a"), actor("b")]));
    let deferred = |id: &str, n: usize| {
        Json::object()
            .set("native_trade_id", Json::str(format!("{venue}t{n}")))
            .set("input", Json::int(1))
            .set("strategy", Json::str(id))
            .set("reversible", Json::Bool(id == "b"))
    };
    let mut selected = vec![deferred("b", 2)];
    if both {
        selected.push(deferred("a", 1));
    }
    Json::object()
        .set("schema", Json::str("local-cash-paper/1"))
        .set("request", request)
        .set("deferred", Json::array(selected))
}

fn run(input: &Json, through: usize, prior: Option<&Json>, page: Option<&Json>) -> Result<Json> {
    let mut bytes = input.canonical_bytes();
    let mut append = |value: &Json| {
        bytes.push(b'\n');
        bytes.extend(value.canonical_bytes());
        Digest::of_json(value).hex()
    };
    let previous = prior.map(&mut append);
    let notice = page.map(append);
    run_cash_paper(
        bytes.as_slice(),
        &Digest::of_json(input).hex(),
        through,
        previous.as_deref(),
        notice.as_deref(),
    )
}

fn book<'a>(report: &'a Json, owner: &str) -> &'a Json {
    report
        .get("portfolio")
        .unwrap()
        .get("strategies")
        .unwrap()
        .get(owner)
        .unwrap()
}

fn first(hold: &Json) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
        .set("hold", hold.clone())
        .set(
            "fact_id",
            Json::str(format!("charged-{}", hold.str_field("strategy").unwrap())),
        )
        .set("fee", hold.get("reserved").unwrap().clone())
        .set("at_ns", Json::int(23))
}

fn reverse(first: &Json) -> Json {
    Json::object()
        .set("schema", Json::str("local-paper-quote-reversal/1"))
        .set("hold", first.get("hold").unwrap().clone())
        .set("fact_id", Json::str("returned-b"))
        .set("replaces", Json::str(Digest::of_json(first).hex()))
        .set("fee", Json::str("0"))
        .set("at_ns", Json::int(24))
}

fn page(report: &Json, opaque: bool, fees: &[Json], reversals: &[Json], cash: &str) -> Json {
    let at = if reversals.is_empty() { 23 } else { 24 };
    let balance = |asset: &str, amount: &str| {
        Json::object()
            .set("asset", Json::str(asset))
            .set("free", Json::str(amount))
            .set("locked", Json::str("0"))
    };
    let balances = if opaque {
        vec![balance("JADE", "2.5"), balance("OCHRE", cash)]
    } else {
        vec![balance("BTC", "1.6"), balance("USD", cash)]
    };
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str("cash"))
        .set("account", Json::str("isolated"))
        .set(
            "venue",
            Json::str(if opaque { "v-8k72" } else { "local-cash" }),
        )
        .set("product", Json::str("SPOT"))
        .set("cutoff_ns", Json::int(at))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(at))
                .set("complete", Json::Bool(true)),
        )
        .set("balances", Json::array(balances))
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![]))
        .set("paper_first_fees", Json::array(fees.to_vec()));
    Json::object()
        .set("schema", Json::str("local-cash-charge-page/1"))
        .set("input_sha256", report.get("input_sha256").unwrap().clone())
        .set(
            "journal_sha256",
            Json::str(Digest::of_json(report.get("journal").unwrap()).hex()),
        )
        .set("through", Json::int(2))
        .set("statement", statement)
        .set("reversals", Json::array(reversals.to_vec()))
}

#[test]
fn original_book_late_charge_and_full_reversal_survive_each_cut() {
    for (opaque, amount, paid_cash, returned_cash) in [
        (false, "0.08", "639.84", "639.92"),
        (true, "0.296", "639.408", "639.704"),
    ] {
        let input = request(opaque, false);
        let before = run(&input, 1, None, None).unwrap();
        let held = run(&input, 2, Some(&before), None).unwrap();
        let reference = run(&input, 2, None, None)
            .unwrap()
            .set("submissions", Json::int(0));
        assert_eq!(held, reference);
        assert_eq!(held.str_field("status").unwrap(), "PENDING_FEES");
        assert_eq!(book(&held, "a").str_field("fees").unwrap(), amount);
        assert_eq!(
            book(&held, "b").str_field("reserved_quote").unwrap(),
            amount
        );
        let row = first(&array(&held, "pending_fees").unwrap()[0]);
        let fees = [row.clone(), row.clone()];
        let first_page = page(&held, opaque, &fees, &[], paid_cash);
        let paid = run(&input, 2, Some(&held), Some(&first_page)).unwrap();
        assert_eq!(book(&held, "a"), book(&paid, "a"));
        assert_eq!(book(&paid, "b").str_field("fees").unwrap(), amount);
        assert_eq!(book(&paid, "b").str_field("reserved_quote").unwrap(), "0");
        assert_eq!(
            run(&input, 2, Some(&paid), Some(&first_page)).unwrap(),
            paid
        );
        let reversal = reverse(&row);
        let second = page(
            &paid,
            opaque,
            &fees,
            &[reversal.clone(), reversal],
            returned_cash,
        );
        let after = run(&input, 2, Some(&paid), Some(&second)).unwrap();
        assert_eq!(book(&after, "a"), book(&paid, "a"));
        assert_eq!(book(&after, "b").str_field("fees").unwrap(), "0");
        assert_eq!(book(&after, "b").str_field("cash").unwrap(), "320");
        assert_eq!(run(&input, 2, Some(&after), Some(&second)).unwrap(), after);
        let end = run(&input, 3, Some(&after), None).unwrap();
        assert_eq!(run(&input, 3, Some(&paid), Some(&second)).unwrap(), end);
        assert_eq!(end.int_field("submissions").unwrap(), 0);
        assert_eq!(end.int_field("orders").unwrap(), 2);
        assert_eq!(end.get("responses"), before.get("responses"));
        assert_eq!(end.str_field("status").unwrap(), "COMPLETE");
        assert_eq!(run(&input, 3, Some(&end), None).unwrap(), end);
    }
}

#[test]
fn incomplete_cross_owner_stale_or_edited_proof_never_releases_a_hold() {
    let input = request(false, true);
    let initial = run(&input, 2, None, None).unwrap();
    let held = run(&input, 2, Some(&initial), None).unwrap();
    let firsts = array(&held, "pending_fees")
        .unwrap()
        .iter()
        .map(first)
        .collect::<Vec<_>>();
    let a = firsts[0].clone();
    let b = firsts[1].clone();
    let swapped = b.clone().set(
        "hold",
        b.get("hold")
            .unwrap()
            .clone()
            .set("strategy", Json::str("a")),
    );
    let wrong = b.clone().set("fee", Json::str("0"));
    for facts in [
        vec![],
        vec![a.clone()],
        vec![a.clone(), swapped],
        vec![a.clone(), b.clone(), wrong],
        vec![a.clone(), b.clone().set("fact_id", Json::str("charged-a"))],
    ] {
        let bad = page(&held, false, &facts, &[], "639.84");
        assert!(run(&input, 2, Some(&held), Some(&bad)).is_err());
    }
    let wrong_cash = page(&held, false, &firsts, &[], "640");
    assert!(run(&input, 2, Some(&held), Some(&wrong_cash)).is_err());
    assert_eq!(run(&input, 2, Some(&held), None).unwrap(), held);
    let good = page(&held, false, &firsts, &[], "639.84");
    let paid = run(&input, 2, Some(&held), Some(&good)).unwrap();
    let reversal = reverse(&b);
    for changed in [
        reverse(&a),
        reversal
            .clone()
            .set("replaces", Json::str(Digest::of_json(&a).hex())),
        reversal.clone().set("fee", Json::str("-1")),
        reversal.clone().set("at_ns", Json::int(23)),
    ] {
        let bad = page(&paid, false, &firsts, &[changed], "639.92");
        assert!(run(&input, 2, Some(&paid), Some(&bad)).is_err());
    }
    let altered = paid
        .clone()
        .set("charge_pages", Json::array(vec![wrong_cash]));
    assert!(run(&input, 2, Some(&altered), None).is_err());
    let missing = paid.clone().set("responses", Json::array(vec![]));
    assert!(run(&input, 2, Some(&missing), None).is_err());
    let live = input.clone().set(
        "request",
        input
            .get("request")
            .unwrap()
            .clone()
            .set("mode", Json::str("LIVE")),
    );
    assert!(run(&live, 1, None, None).is_err());
}
