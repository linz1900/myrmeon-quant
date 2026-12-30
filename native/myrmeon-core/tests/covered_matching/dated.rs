#[path = "epochs.rs"]
mod epochs;

use super::*;
use myrmeon_core::delivery::journal::{inspect, simulate_suffix, Witness};
use myrmeon_core::event::DomainEvent;

fn seal(input: &Json, rows: &Json) -> Witness {
    Witness {
        input: Digest::of_json(input),
        through: rows.as_array().unwrap().len(),
        archive: Digest::of_json(rows),
    }
}
fn packet(events: &[DomainEvent]) -> Json {
    Json::array(events.iter().map(DomainEvent::to_json).collect())
}
fn advance(input: &Json, old: &[DomainEvent], end: usize) -> Vec<DomainEvent> {
    let rows = packet(old);
    let mut next = old.to_vec();
    next.extend(simulate_suffix(input, &rows, seal(input, &rows), end).unwrap());
    next
}

fn fx(days: i64) -> Json {
    let buy_eur = buy(T, "buy-eur", "alpha", "1", 0);
    let s = session(
        "PAPER",
        vec![
            book(T, "i-17", 1, "2"),
            buy_eur.clone(),
            buy_eur,
            sell(T, "again", "1", 0),
            clock(DUE),
            clock(DUE),
        ],
    );
    let c = s.get("account").unwrap().clone();
    let term = rows(&c, "listings")[0]
        .clone()
        .set("model", Json::str("cash-fx/1"))
        .set("base", Json::str("EUR"))
        .set("days", Json::int(days));
    s.set("account", c.set("listings", Json::array(vec![term])))
}

#[test]
fn paired_currency_legs_are_unspendable_until_post_and_duplicates_have_no_effect() {
    for days in [0, 1] {
        let s = fx(days);
        let all = advance(&s, &[], 6);
        let effects = rows(&all[1].payload, "effects");
        let first = effects[0].get("obligation").unwrap();
        assert_eq!(first.str_field("pay").unwrap(), "USD");
        assert_eq!(first.str_field("receive").unwrap(), "EUR");
        assert_eq!(first.str_field("payable").unwrap(), "50.05");
        assert_eq!(first.str_field("receivable").unwrap(), "1");
        assert_eq!(effects.len(), if days == 0 { 2 } else { 1 });
        let post = if days == 0 {
            &effects[1]
        } else {
            &rows(&all[4].payload, "effects")[0]
        };
        assert_eq!(post.str_field("id"), first.str_field("id"));
        assert_eq!(post.str_field("kind").unwrap(), "POST");
        assert_eq!(all[2].financial_revision, all[1].financial_revision);
        assert_eq!(all[5].financial_revision, all[4].financial_revision);
        for key in ["orders", "effects", "fills"] {
            assert!(rows(&all[2].payload, key).is_empty() && rows(&all[5].payload, key).is_empty());
        }
        for n in 1..=6 {
            let archive = packet(&all[..n]);
            let state = inspect(&s, &archive, seal(&s, &archive)).unwrap();
            assert_eq!(state, cut(&s, n));
            if n < 6 {
                assert_eq!(advance(&s, &all[..n], 6), all);
            }
            if n == 4 {
                order(
                    &state,
                    "again",
                    "alpha",
                    if days == 1 { "INSUFFICIENT" } else { "FILLED" },
                    if days == 1 { "0" } else { "1" },
                );
            }
            if days == 1 && n >= 5 {
                balance(&state, "alpha", "EUR", "1", "0");
            }
        }
    }
}

#[test]
fn missing_leg_duplicate_post_and_self_consistent_rewrites_fail_before_continuation() {
    let s = fx(1);
    let all = advance(&s, &[], 5);
    let original = packet(&all);
    let trusted = seal(&s, &original);
    for n in [0, 1, 4] {
        assert!(inspect(&s, &packet(&all[..n]), trusted).is_err());
    }
    assert!(inspect(
        &s,
        &original,
        Witness {
            archive: Digest::ZERO,
            ..trusted
        }
    )
    .is_err());
    assert!(inspect(&fx(0), &original, trusted).is_err());
    assert!(inspect(&s, &packet(&[]), seal(&s, &packet(&[]))).is_err());
    assert!(simulate_suffix(&s, &original, trusted, 5).is_err());
    let commit = rows(&all[1].payload, "effects")[0].clone();
    let leg = commit.get("obligation").unwrap().clone();
    let post = rows(&all[4].payload, "effects")[0].clone();
    for (idx, key, value) in [
        (
            1,
            "effects",
            Json::array(vec![
                commit.set("obligation", leg.set("receive", Json::Null))
            ]),
        ),
        (4, "effects", Json::array(vec![post.clone(), post])),
        (4, "effects", Json::array(vec![])),
        (1, "orders", Json::array(vec![])),
        (1, "fills", Json::array(vec![])),
        (4, "report", Json::str(Digest::ZERO.hex())),
        (4, "source", clock(DUE - 1)),
    ] {
        let mut changed = all.clone();
        changed[idx].payload = changed[idx].payload.clone().set(key, value);
        if key == "source" {
            changed[idx].logical_time.ticks_ns = DUE - 1;
        }
        for j in idx..changed.len() {
            if j > 0 {
                changed[j].causal_refs = vec![changed[j - 1].event_id];
            }
            let row = &mut changed[j];
            row.payload_digest = Digest::of_json(&row.payload);
            row.event_id = row.compute_event_id();
            assert_eq!(DomainEvent::from_json(&row.to_json()).unwrap(), *row);
        }
        let bad = packet(&changed);
        for witness in [trusted, seal(&s, &bad)] {
            assert!(inspect(&s, &bad, witness).is_err());
            assert!(simulate_suffix(&s, &bad, witness, 6).is_err());
        }
    }
    for (key, value) in [
        ("strategy_instance", Json::str("alpha")),
        ("logical_run", Json::str("other")),
        ("provenance", Json::str("unrelated")),
        ("auth_generation", Json::int(1)),
        ("causal_refs", Json::array(vec![])),
        ("unknown", Json::Bool(true)),
    ] {
        assert!(DomainEvent::from_json(&all[1].to_json().set(key, value)).is_err());
    }
    let mut extra = original.as_array().unwrap().clone();
    extra[2] = extra[2].clone().set("unknown", Json::Bool(true));
    let extra = Json::array(extra);
    assert!(inspect(&s, &extra, seal(&s, &extra)).is_err());
}

#[test]
fn a_single_clock_flush_can_execute_and_discharge_under_the_admission_fee() {
    let s = session(
        "BACKTEST",
        vec![
            book(T, "i-17", 1, "1"),
            buy(T, "wait", "alpha", "2", 10),
            clock(DUE),
            clock(DUE),
        ],
    );
    let c = s.get("account").unwrap().clone();
    let term = rows(&c, "listings")[0].clone();
    let fee = term
        .get("fee")
        .unwrap()
        .clone()
        .set("until_ns", Json::int(T + 5));
    let s = s.set(
        "account",
        c.set("listings", Json::array(vec![term.set("fee", fee)])),
    );
    let queued = advance(&s, &[], 2);
    let all = advance(&s, &queued, 4);
    assert_eq!(all, advance(&s, &[], 4));
    let effects = rows(&all[2].payload, "effects");
    assert_eq!(effects.len(), 2);
    assert_eq!(
        effects[0].get("obligation").unwrap().str_field("id"),
        effects[1].str_field("id")
    );
    assert_eq!(
        rows(&all[2].payload, "fills")[0].str_field("fee").unwrap(),
        "0.05"
    );
    let h = packet(&all);
    let end = inspect(&s, &h, seal(&s, &h)).unwrap();
    order(&end, "wait", "alpha", "PARTIAL", "1");
    balance(&end, "alpha", "USD", "199.95", "0");
    balance(&end, "alpha", "AAPL", "1", "0");
    assert_eq!(end, cut(&s, 4));
}
