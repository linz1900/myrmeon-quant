use super::*;
use myrmeon_core::delivery::journal::custody::{reconcile, Receipt};

fn witness(doc: &Json, events: &[DomainEvent]) -> (Receipt, Json) {
    let n = events.len();
    let report = cut(doc, n);
    let account = doc.get("account").unwrap();
    let statement = Json::object()
        .set("schema", Json::str("local-covered-statement/1"))
        .set("from", Json::int(1))
        .set("through", Json::int(n as i64))
        .set("coverage", Json::str("COMPLETE"))
        .set("venue", account.get("venue").unwrap().clone())
        .set("wallet", account.get("wallet").unwrap().clone())
        .set("mode", account.get("mode").unwrap().clone())
        .set("orders", report.get("orders").unwrap().clone())
        .set("fills", report.get("fills").unwrap().clone())
        .set("pending", report.get("pending").unwrap().clone())
        .set("ledger", report.get("ledger").unwrap().clone())
        .set("sales", report.get("sales").unwrap().clone());
    let input = Digest::of_json(doc);
    let original = Json::object()
        .set("schema", Json::str("local-covered-custody/1"))
        .set("input", Json::str(input.hex()))
        .set("through", Json::int(n as i64))
        .set("events", packet(events))
        .set("statement", statement);
    (
        Receipt {
            input,
            through: n,
            epoch: events[n - 1].stream_epoch,
            bundle: Digest::of_json(&original),
        },
        original,
    )
}

#[test]
fn lineage_cannot_rewind_skip_or_relabel_the_durable_prefix() {
    let doc = fx(1);
    let mut events = advance(&doc, &[], 2);
    let (first, old) = witness(&doc, &events);
    for (epoch, end) in [(0, 3), (3, 3), (2, 2), (2, 7)] {
        assert!(reconcile(&doc, &events, Some(&old), first)
            .unwrap()
            .simulate(epoch, end)
            .is_err());
    }
    let second = reconcile(&doc, &events, Some(&old), first)
        .unwrap()
        .simulate(2, 4)
        .unwrap();
    assert_eq!(second[0].causal_refs, vec![events[1].event_id]);
    assert_eq!(second[0].financial_revision, events[1].financial_revision);
    events.extend(second);
    let (pin, original) = witness(&doc, &events);
    let strict = packet(&events);
    assert!(inspect(&doc, &strict, seal(&doc, &strict)).is_err());
    assert!(simulate_suffix(&doc, &strict, seal(&doc, &strict), 5).is_err());
    assert!(reconcile(&doc, &events, Some(&old), first).is_err());
    assert!(reconcile(&doc, &events, Some(&original), Receipt { epoch: 1, ..pin }).is_err());
    let restore = || reconcile(&doc, &events, Some(&original), pin).unwrap();
    assert!(restore().simulate(1, 5).is_err());
    assert_eq!(restore().report(), &cut(&doc, 4));
    let mut all = events.clone();
    all.extend(restore().simulate(3, 6).unwrap());
    let (p, bundle) = witness(&doc, &all);
    let done = reconcile(&doc, &all, Some(&bundle), p).unwrap();
    assert_eq!(done.report(), &cut(&doc, 6));
    balance(done.report(), "alpha", "EUR", "1", "0");
    assert_eq!(rows(&all[4].payload, "effects").len(), 1);
    assert!(rows(&all[5].payload, "effects").is_empty());
    for (index, epoch) in [(0, 2), (2, 3), (3, 1), (5, 2)] {
        // A new local digest and a fully reissued causal suffix cannot
        // repair an invalid writer transition.
        let mut rewritten = all.clone();
        rewritten[index].stream_epoch = epoch;
        for j in index..rewritten.len() {
            if j > 0 {
                rewritten[j].causal_refs = vec![rewritten[j - 1].event_id];
            }
            rewritten[j].event_id = rewritten[j].compute_event_id();
        }
        let (forged, body) = witness(&doc, &rewritten);
        assert!(reconcile(&doc, &rewritten, Some(&body), forged).is_err());
    }
}

#[test]
fn incomplete_native_coverage_cannot_release_an_obligation() {
    let doc = fx(1);
    let events = advance(&doc, &[], 4);
    let (pin, original) = witness(&doc, &events);
    assert!(reconcile(&doc, &events, None, pin).is_err());
    let statement = original.get("statement").unwrap();
    for (key, val) in [
        ("wallet", Json::str("other")),
        ("mode", Json::str("BACKTEST")),
        ("venue", Json::str("other")),
        ("coverage", Json::str("UNKNOWN")),
        ("from", Json::int(2)),
        ("through", Json::int(5)),
        ("pending", Json::array(vec![])),
        ("orders", Json::array(vec![])),
        ("fills", Json::array(vec![])),
        ("sales", Json::Null),
        ("ledger", Json::Null),
        ("unresolved", Json::Bool(true)),
    ] {
        let changed = original
            .clone()
            .set("statement", statement.clone().set(key, val));
        let replaced = Receipt {
            bundle: Digest::of_json(&changed),
            ..pin
        };
        for proof in [pin, replaced] {
            assert!(
                reconcile(&doc, &events, Some(&changed), proof).is_err(),
                "{key}"
            );
        }
    }
    let original_state = reconcile(&doc, &events, Some(&original), pin).unwrap();
    balance(original_state.report(), "alpha", "USD", "199.95", "50.05");
    order(
        original_state.report(),
        "again",
        "alpha",
        "INSUFFICIENT",
        "0",
    );
}

#[test]
fn reimport_requires_every_original_generation_before_emitting_the_first_row() {
    use myrmeon_core::delivery::journal::custody::restore_batch;
    let doc = fx(1);
    let mut all = advance(&doc, &[], 2);
    for (epoch, end) in [(2, 4), (3, 6)] {
        let (pin, body) = witness(&doc, &all);
        let suffix = reconcile(&doc, &all, Some(&body), pin)
            .unwrap()
            .simulate(epoch, end)
            .unwrap();
        all.extend(suffix);
    }
    let (pin, bundle) = witness(&doc, &all);
    for limit in [0, 129] {
        assert!(restore_batch(&doc, &[], Some(&bundle), pin, limit).is_err());
    }
    for count in 0..=6 {
        let prefix = &all[..count];
        assert!(restore_batch(&doc, prefix, None, pin, 2).is_err());
        let slice = restore_batch(&doc, prefix, Some(&bundle), pin, 128).unwrap();
        let end = if count == 6 { 6 } else { (count / 2 + 1) * 2 };
        assert_eq!(slice, all[count..end]);
        let short = restore_batch(&doc, prefix, Some(&bundle), pin, 1).unwrap();
        assert_eq!(short, all[count..(count + 1).min(6)]);
        assert_eq!(
            reconcile(&doc, prefix, Some(&bundle), pin).is_ok(),
            count == 6
        );
    }
    let mut wrong = all.clone();
    wrong[1].provenance = "other".into();
    assert!(restore_batch(&doc, &wrong[..2], Some(&bundle), pin, 1).is_err());
    wrong = all.clone();
    wrong.push(all[5].clone());
    assert!(restore_batch(&doc, &wrong, Some(&bundle), pin, 1).is_err());
    let mut rows = rows(&bundle, "events").to_vec();
    rows[5] = rows[5].clone().set(
        "causal_refs",
        Json::array(vec![Json::str(Digest::ZERO.hex())]),
    );
    let broken = bundle.clone().set("events", Json::array(rows));
    let incomplete = bundle.clone().set(
        "statement",
        bundle
            .get("statement")
            .unwrap()
            .clone()
            .set("coverage", Json::str("UNKNOWN")),
    );
    for changed in [broken, incomplete] {
        let repinned = Receipt {
            bundle: Digest::of_json(&changed),
            ..pin
        };
        assert!(restore_batch(&doc, &[], Some(&changed), repinned, 1).is_err());
    }
}

#[test]
fn one_multi_price_ioc_restores_as_a_unit_across_three_epochs() {
    use myrmeon_core::delivery::journal::custody::restore_batch;
    use myrmeon_core::fee_rules::FeeOrder;
    for mode in ["BACKTEST", "PAPER"] {
        let levels = Json::array(vec![level("50", "1"), level("51", "1"), level("52", "1")]);
        let request = buy(T, "sweep", "alpha", "4", 5).set("limit", Json::str("52"));
        let doc = session(
            mode,
            vec![
                book(T, "i-17", 1, "1").set("asks", levels),
                request.clone(),
                request,
                clock(T + 5),
                clock(DUE - 1),
                clock(DUE),
                clock(DUE),
            ],
        )
        .set("model", Json::str("levels-ioc/1"));
        let mut all = advance(&doc, &[], 3);
        let (first, image) = witness(&doc, &all);
        let queued = reconcile(&doc, &all, Some(&image), first).unwrap();
        assert!(rows(queued.report(), "fills").is_empty());
        all.extend(queued.simulate(2, 5).unwrap());
        let (second, pending) = witness(&doc, &all);
        let at_fill = reconcile(&doc, &all, Some(&pending), second).unwrap();
        assert_eq!(rows(&all[3].payload, "fills").len(), 3);
        assert_eq!(rows(&all[3].payload, "effects").len(), 3);
        assert_eq!(rows(at_fill.report(), "pending").len(), 3);
        let order = &rows(at_fill.report(), "orders")[0];
        let snapshot = order.get("fee_order").unwrap();
        let fees = FeeOrder::restore(snapshot, Digest::of_json(snapshot)).unwrap();
        assert_eq!(fees.charged(), Cash::parse("0.153").unwrap());
        assert_eq!(fees.held(), Cash::ZERO);
        assert_eq!(rows(snapshot, "facts").len(), 7);
        let statement = pending.get("statement").unwrap();
        let mut short = rows(snapshot, "facts").to_vec();
        short.remove(3);
        let altered = order.clone().set(
            "fee_order",
            snapshot.clone().set("facts", Json::array(short)),
        );
        let forged = pending.clone().set(
            "statement",
            statement.clone().set("orders", Json::array(vec![altered])),
        );
        let resealed = Receipt {
            bundle: Digest::of_json(&forged),
            ..second
        };
        assert!(restore_batch(&doc, &[], Some(&forged), resealed, 1).is_err());
        all.extend(at_fill.simulate(3, 7).unwrap());
        assert_eq!(rows(&all[5].payload, "effects").len(), 3);
        assert!(rows(&all[6].payload, "effects").is_empty());
        let (pin, bundle) = witness(&doc, &all);
        let mut loaded = vec![];
        for count in [3, 5, 7] {
            let next = restore_batch(&doc, &loaded, Some(&bundle), pin, 128).unwrap();
            loaded.extend(next);
            assert_eq!(loaded.len(), count);
            assert_eq!(
                reconcile(&doc, &loaded, Some(&bundle), pin).is_ok(),
                count == 7
            );
        }
        assert_eq!(loaded, all);
        let final_book = reconcile(&doc, &loaded, Some(&bundle), pin).unwrap();
        assert_eq!(final_book.report(), &cut(&doc, 7));
        balance(final_book.report(), "alpha", "AAPL", "3", "0");
        balance(final_book.report(), "alpha", "USD", "96.847", "0");
    }
}
