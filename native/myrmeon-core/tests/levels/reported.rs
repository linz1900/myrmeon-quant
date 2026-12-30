use super::*;

fn receipt(
    t: i64,
    id: &str,
    owner_order: &str,
    fill: &Json,
    amount: &str,
    prior: Option<&str>,
) -> Json {
    Json::object()
        .set("type", Json::str("FEE"))
        .set("at_ns", Json::int(t))
        .set("id", Json::str(id))
        .set("order", Json::str(owner_order))
        .set("strategy", Json::str("alpha"))
        .set("asset", Json::str("USD"))
        .set("delivery", fill.get("delivery").unwrap().clone())
        .set("amount", Json::str(amount))
        .set("prior", prior.map_or(Json::Null, Json::str))
}

#[test]
fn signed_allocation_uses_the_full_quantity_width_and_the_last_confirmed_amount() {
    let entry =
        book(T, 1, &["1"], &["2"]).set("asks", Json::array(vec![level("2", "120000000000")]));
    let exit =
        book(SALE, 2, &["1"], &["2"]).set("bids", Json::array(vec![level("1", "40000000000")]));
    for mode in ["PAPER", "BACKTEST"] {
        let mut events = vec![
            entry.clone(),
            buy(T, "entry", "120000000000", "2"),
            clock(DUE),
            exit.clone(),
            buy(SALE, "exit", "40000000000", "1").set("side", Json::str("SELL")),
            clock(FINAL),
        ];
        let mut doc = session(mode, events.clone()).set("model", Json::str("reported-ioc/1"));
        let mut a = doc.get("account").unwrap().clone();
        let cash = Json::object()
            .set("asset", Json::str("USD"))
            .set("amount", Json::str("500000000000"));
        a = a.set("funds", Json::array(vec![cash.clone()])).set(
            "allocations",
            Json::array(vec![cash.set("strategy", Json::str("alpha"))]),
        );
        doc = doc.set("account", a);
        let missing = cut(&doc, 6);
        let f = rows(&missing, "fills");
        assert_eq!(f.len(), 2);
        assert_eq!(missing.str_field("status").unwrap(), "PENDING");
        let initial = receipt(FINAL + 1, "paid", "entry", &f[0], "0.03", None);
        let refund = receipt(
            FINAL + 2,
            "refund",
            "entry",
            &f[0],
            "-3000000000000000000000.00000002",
            Some("paid"),
        );
        events.extend([
            initial.clone(),
            refund,
            initial.set("at_ns", Json::int(FINAL + 3)),
            receipt(FINAL + 4, "adjust", "entry", &f[0], "0.05", Some("refund")),
            receipt(FINAL + 5, "exit-fee", "exit", &f[1], "0", None),
        ]);
        doc = doc.set("events", Json::array(events));
        let corrected = cut(&doc, 8);
        assert_eq!(
            rows(&corrected, "sales")[0]
                .str_field("realized_entry_fee")
                .unwrap(),
            "-1000000000000000000000"
        );
        let buy = order(&corrected, "entry", "FILLED", "120000000000");
        assert_eq!(
            rows(buy, "fee_state")[0]
                .str_field("open_entry_fee")
                .unwrap(),
            "-2000000000000000000000.00000002"
        );
        let repeated = resume(&doc, &corrected, 9);
        for key in ["ledger", "orders", "sales", "fills"] {
            assert_eq!(corrected.get(key), repeated.get(key));
        }
        let final_state = resume(&doc, &repeated, 11);
        assert_eq!(final_state.str_field("status").unwrap(), "COMPLETE");
        assert_eq!(
            rows(&final_state, "sales")[0]
                .str_field("realized_entry_fee")
                .unwrap(),
            "0.01666666"
        );
        fee_paid(&final_state, "0.05");
        balance(&final_state, "alpha", "USD", "299999999999.95", "0");
    }
}

#[cfg(feature = "local-covered-journal")]
#[test]
fn a_report_can_trigger_delivery_in_the_same_transition_and_duplicate_after_restart() {
    use myrmeon_core::delivery::journal::{inspect, simulate_suffix, Witness};
    let mut events = vec![book(T, 1, &["49"], &["50"]), buy(T, "buy", "1", "50")];
    let doc = session("PAPER", events.clone()).set("model", Json::str("reported-ioc/1"));
    let filled = cut(&doc, 2);
    let report = receipt(DUE, "late", "buy", &rows(&filled, "fills")[0], "0", None);
    events.extend([report.clone(), report.set("at_ns", Json::int(DUE + 1))]);
    let doc = doc.set("events", Json::array(events));
    let mut archive = Json::array(vec![]);
    let witness = |a: &Json| Witness {
        input: Digest::of_json(&doc),
        through: a.as_array().unwrap().len(),
        archive: Digest::of_json(a),
    };
    for n in 1..=4 {
        let next = simulate_suffix(&doc, &archive, witness(&archive), n).unwrap();
        let [row] = &next[..] else {
            panic!("expected a single transition")
        };
        let effects = rows(&row.payload, "effects");
        if n == 3 {
            assert_eq!(effects.len(), 2);
            assert_eq!(effects[0].str_field("kind").unwrap(), "POST");
            assert_eq!(effects[1].str_field("kind").unwrap(), "FEE");
            assert_eq!(effects[1].str_field("released").unwrap(), "0.05");
        }
        if n == 4 {
            assert!(effects.is_empty());
            assert_eq!(
                row.financial_revision as i64,
                archive.as_array().unwrap()[2]
                    .int_field("financial_revision")
                    .unwrap()
            );
        }
        let mut history = archive.as_array().unwrap().clone();
        history.push(row.to_json());
        archive = Json::array(history);
        assert_eq!(
            inspect(&doc, &archive, witness(&archive)).unwrap(),
            cut(&doc, n)
        );
    }
}
