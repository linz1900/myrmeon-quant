//! RC3 zero-fill cases. Both local attempts were handed off. The venue
//! may show either, both, or an additional indistinguishable manual bid.
//! Only an explicit accepted report establishes the native binding.
use super::*;

#[path = "placement_pg.rs"]
mod placement_pg;

const A: i64 = 701;
const B: i64 = 702;
const MANUAL: i64 = 703;

fn wallet(cut: &VenueCut, free: &str, locked: &str) -> Json {
    let balances = Json::parse(
        r#"[{"asset":"USDT"},
        {"asset":"BTC","free":"0","locked":"0"},
        {"asset":"ETH","free":"0.1","locked":"0"}]"#,
    )
    .unwrap();
    let Json::Array(mut balances) = balances else {
        unreachable!()
    };
    balances[0] = balances[0]
        .clone()
        .set("free", Json::str(free))
        .set("locked", Json::str(locked));
    cut.scan
        .wallet
        .clone()
        .set("balances", Json::array(balances))
        .set(
            "openOrderCount",
            Json::int(cut.scan.pages[0].orders.len() as i64),
        )
}

fn bids(books: &Books, ids: &[i64], aliases: &[i64]) -> VenueCut {
    let mut cut = VenueCut::read(books);
    let template = cut.scan.pages[0].orders[0].clone();
    cut.scan.pages[0].orders = ids
        .iter()
        .map(|&id| {
            let row = template.clone().set("orderId", Json::int(id));
            if aliases.contains(&id) {
                let bid = &books.bids[match id {
                    A => 0,
                    B => 1,
                    _ => unreachable!(),
                }];
                row.set("clientOrderId", Json::str(bid.client_order_id.as_str()))
            } else {
                row
            }
        })
        .collect();
    let (free, locked) = match ids.len() {
        1 => ("9979.99", "10"),
        2 => ("9969.99", "20"),
        3 => ("9959.99", "30"),
        _ => unreachable!(),
    };
    let account = wallet(&cut, free, locked);
    cut.with_wallet(account)
}

fn observe(ids: &[i64], bound: &[i64], aliases: &[i64]) -> Books {
    let mut books = Books::unresolved();
    for &id in bound {
        let order = &books.bids[match id {
            A => 0,
            B => 1,
            _ => unreachable!(),
        }];
        let mut accepted = accepted_venue_report(&mut books.sim, order);
        accepted.venue_order_id = id.to_string();
        report(&mut books.sim, accepted);
    }
    prepare_inventory_epoch(&mut books.sim);
    let scan = bids(&books, ids, aliases).scan;
    let rt = &mut books.sim.rt;
    let ledger = rt.core().ledger().to_state_json();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    assert!(rt
        .core_mut()
        .observe_spot_inventory(&scan, &logical, &mono)
        .unwrap());
    flush_core_events(rt);
    settle_journal(&mut books.sim);
    let core = books.sim.rt.core();
    assert_eq!(books.sim.rt.journal.durable_prefix(), core.seq());
    assert_eq!(core.ledger().to_state_json(), ledger);
    let quote = AssetId::new("USDT").unwrap();
    let btc = AssetId::new("BTC").unwrap();
    assert_eq!(core.ledger().total(&btc).unwrap(), Cash::ZERO);
    assert_eq!(
        core.ledger().allocated_reserved(&quote).unwrap(),
        cash("20.02")
    );
    let view = core.spot_inventory().unwrap();
    assert_eq!(view.bool_field("history_proven"), Ok(false));
    assert_eq!(view.bool_field("bounded"), Ok(bound.len() == 2));
    let matched = view
        .get("matched_local_orders")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(matched.len(), bound.len());
    for (bid, id) in books.bids.iter().zip([A, B]) {
        let live = core
            .order_by_client_id(bid.client_order_id.as_str())
            .unwrap();
        assert_eq!(live.id, bid.logical_order_id);
        assert_eq!(live.strategy, bid.strategy_instance);
        assert_eq!(
            live.venue_order_id,
            bound.contains(&id).then(|| id.to_string())
        );
        assert_eq!(
            live.state.as_str(),
            if bound.contains(&id) {
                "ACKED"
            } else {
                "UNKNOWN"
            }
        );
        assert_eq!(live.reserved_cash, cash("10.01"));
        assert_eq!(live.filled_qty, Cash::ZERO);
        assert_eq!(live.fees, Cash::ZERO);
        assert!(live.fills.is_empty());
        let book = core.ledger().strategy(&bid.strategy_instance).unwrap();
        assert_eq!(book.assets.balance(&quote).free, cash("19.99"));
        assert_eq!(book.assets.balance(&quote).reserved, cash("10.01"));
        assert_eq!(book.fees_paid, Cash::ZERO);
        assert!(book.lots.is_empty());
        if bound.contains(&id) {
            let row = matched
                .values()
                .find(|r| r.str_field("strategy") == Ok(bid.strategy_instance.as_str()))
                .unwrap();
            assert_eq!(
                row.get("native_key")
                    .unwrap()
                    .str_field("native_id")
                    .unwrap(),
                id.to_string()
            );
            assert_eq!(row.str_field("reserved_debit"), Ok("10.01"));
        }
    }
    let outside = ids.len() - bound.len();
    assert_eq!(core.external_order_obligations().len(), outside);
    for id in ids.iter().filter(|id| !bound.contains(id)) {
        let native = id.to_string();
        let fact = core
            .external_order_obligations()
            .find(|f| f.get("native_key").unwrap().str_field("native_id") == Ok(native.as_str()))
            .unwrap();
        assert_eq!(
            fact.get("native_key").unwrap().str_field("instrument"),
            Ok("BTCUSDT")
        );
        assert_eq!(fact.str_field("attribution"), Ok("EXTERNAL"));
        assert_eq!(fact.str_field("execution_state"), Ok("OPEN"));
        assert_eq!(fact.str_field("cumulative_qty"), Ok("0"));
        assert_eq!(fact.str_field("principal"), Ok("10"));
        assert_eq!(fact.str_field("fee_hold"), Ok("0.01"));
        assert_eq!(fact.str_field("required_hold"), Ok("10.01"));
    }
    let usdt = view.get("resources").unwrap().get("USDT").unwrap();
    let locked = ["0", "10", "20", "30"][ids.len()];
    assert_eq!(usdt.str_field("local_reserved"), Ok("20.02"));
    assert_eq!(usdt.str_field("local_required"), Ok("20.02"));
    assert_eq!(
        usdt.str_field("external_principal"),
        Ok(["0", "10", "20", "30"][outside])
    );
    assert_eq!(
        usdt.str_field("external_fee"),
        Ok(["0", "0.01", "0.02", "0.03"][outside])
    );
    assert_eq!(usdt.str_field("venue_locked"), Ok(locked));
    assert_eq!(usdt.str_field("lock_overlap"), Ok(locked));
    assert_eq!(
        usdt.str_field("effective_hold"),
        Ok(["20.02", "30.03", "40.04", "50.05"][outside])
    );
    if bound.len() == 2 {
        assert_eq!(
            usdt.str_field("usable"),
            Ok(if outside == 0 { "9969.97" } else { "9959.96" })
        );
    } else {
        assert_eq!(usdt.get("usable"), Some(&Json::Null));
    }
    books.assert_receipts(None);
    books
}

#[test]
fn rc3_identical_bids_only_native_bindings_offset_local_holds() {
    for visible in [&[A][..], &[B], &[A, B]] {
        for extra in [false, true] {
            let mut ids = visible.to_vec();
            if extra {
                ids.push(MANUAL);
            }
            observe(&ids, &[], &[]);
            observe(&ids, visible, visible);
            if ids.len() > 1 {
                ids.reverse();
                observe(&ids, &[], &[]);
                observe(&ids, visible, visible);
            }
        }
    }
    // A familiar alias without an ACK must not net even one hold.
    for bound in [&[A][..], &[B], &[]] {
        observe(&[MANUAL, B, A], bound, &[A, B]);
    }
}

#[test]
fn rc3_independent_sale_requires_distinct_anonymous_pair_and_full_cover() {
    for ids in [&[A][..], &[B], &[MANUAL, B, A], &[A, A]] {
        let mut books = Books::unresolved();
        let cut = bids(&books, ids, &[]);
        expect_denied(&mut books, cut, "C", 6, Side::Sell);
    }
    for aliases in [&[A][..], &[B], &[A, B]] {
        let mut books = Books::unresolved();
        let cut = bids(&books, &[B, A], aliases);
        expect_denied(&mut books, cut, "C", 6, Side::Sell);
    }

    // The wallet cut is short by one cent relative to the four fees
    // and also disagrees with the ledger. Neither fact can grant C a sale.
    let mut books = Books::unresolved();
    let cut = bids(&books, &[A, B], &[]);
    let short = wallet(&cut, "20.03", "20");
    expect_denied(&mut books, cut.with_wallet(short), "C", 6, Side::Sell);
    let cut = bids(&books, &[A, B], &[]);
    let fee = cut
        .scan
        .wallet
        .clone()
        .set("makerCommission", Json::int(11));
    expect_denied(&mut books, cut.with_wallet(fee), "C", 7, Side::Sell);

    for ids in [[A, B], [B, A]] {
        for (slots, flight) in [(4, "50"), (5, "49.99")] {
            let mut books = Books::with_limits(slots, cash(flight));
            let cut = bids(&books, &ids, &[]);
            expect_denied(&mut books, cut, "C", 6, Side::Sell);
        }
        let mut books = Books::with_limits(5, cash("50"));
        let proof = bids(&books, &ids, &[]).evidence().unwrap();
        approve_c(&mut books, &proof);
    }
}

// This statement confirms the fee already charged by the execution. The
// anonymous sibling and the manual order still lock 10 USDT apiece.
fn confirmation(core: &EconomicCore, fill: &VenueReport, owner: &str) -> Json {
    let cutoff = jsonutil::now_ns().max(fill.time.ticks_ns);
    let row = Json::object()
        .set("kind", Json::str("TRADE_FEE"))
        .set("id", Json::str("late-fee-801"))
        .set("at_ns", Json::int(fill.time.ticks_ns))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str("-0.005"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("strategy", Json::str(owner))
        .set("client_order_id", Json::str(&fill.client_order_id))
        .set("venue_order_id", Json::str(&fill.venue_order_id))
        .set("native_trade_id", Json::str("801"));
    let balances = Json::parse(
        r#"[{"asset":"USDT","free":"9964.985","locked":"20"},
        {"asset":"BTC","free":"0.05","locked":"0"},
        {"asset":"ETH","free":"0.1","locked":"0"}]"#,
    )
    .unwrap();
    Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set(
            "risk_domain",
            Json::str(core.config().descriptor.risk_domain.as_str()),
        )
        .set("venue", Json::str(fill.venue.as_str()))
        .set("account", Json::str(fill.account.as_str()))
        .set("product", Json::str("SPOT"))
        .set("cutoff_ns", Json::int(cutoff))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(cutoff))
                .set("complete", Json::Bool(true)),
        )
        .set("positions", Json::array(vec![]))
        .set("balances", balances)
        .set("settlements", Json::array(vec![row.clone(), row]))
}

fn assert_trade(core: &EconomicCore, bid: &ApprovedOrderRef, native: &str, canceled: bool) {
    let btc = AssetId::new("BTC").unwrap();
    let quote = AssetId::new("USDT").unwrap();
    let live = core.order(&bid.logical_order_id).unwrap();
    let book = core.ledger().strategy(&bid.strategy_instance).unwrap();
    let held = if canceled { Cash::ZERO } else { cash("5.005") };
    assert_eq!(live.strategy, bid.strategy_instance);
    assert_eq!(live.venue_order_id.as_deref(), Some(native));
    assert_eq!(
        live.state.as_str(),
        if canceled {
            "CANCELED"
        } else {
            "PARTIALLY_FILLED"
        }
    );
    assert_eq!(live.filled_qty, cash("0.05"));
    assert_eq!(live.terminal_cumulative_qty, canceled.then(|| cash("0.05")));
    assert_eq!(live.reserved_cash, held);
    assert_eq!(
        live.released,
        if canceled { cash("5.005") } else { Cash::ZERO }
    );
    assert_eq!(live.fees, cash("0.005"));
    let [trade] = live.fills.as_slice() else {
        panic!("expected one BTC execution")
    };
    assert_eq!(trade.native_trade_id, "801");
    assert_eq!(trade.venue_order_id, native);
    assert_eq!(trade.fee, cash("0.005"));
    assert_eq!(trade.fee_asset, quote);
    assert_eq!(book.fees_paid, cash("0.005"));
    assert_eq!(book.assets.balance(&quote).reserved, held);
    assert_eq!(
        book.assets.balance(&quote).free,
        cash(if canceled { "24.995" } else { "19.99" })
    );
    assert_eq!(book.assets.balance(&btc).free, cash("0.05"));
    let [lot] = book.lots.as_slice() else {
        panic!("expected one BTC purchase")
    };
    assert_eq!(lot.asset, btc);
    assert_eq!(lot.qty, cash("0.05"));
    assert_eq!(lot.cost, cash("5"));
    assert_eq!(lot.open_entry_fee().unwrap(), cash("0.005"));
    assert_eq!(core.ledger().total(&btc).unwrap(), cash("0.05"));
    assert_eq!(core.ledger().total(&quote).unwrap(), cash("9984.985"));
    assert_eq!(
        core.ledger().allocated_reserved(&quote).unwrap(),
        cash(if canceled { "10.01" } else { "15.015" })
    );
    assert!(core.capital_domain_uncertain());
    // The old zero-fill estimate cannot be reused after the trade.
    assert!(core.spot_inventory().is_none());
}

fn replay_suffix(books: &Books, image: Json, offset: usize) -> EconomicCore {
    let mut restored = EconomicCore::from_recovery_image(image).unwrap();
    let suffix = &books.sim.recorded_appends.as_ref().unwrap()[offset..];
    assert!(!suffix.is_empty());
    restored.replay_events(suffix).unwrap();
    assert_eq!(
        restored.semantic_digest(),
        books.sim.rt.core().semantic_digest()
    );
    assert_eq!(restored.seq(), books.sim.rt.journal.durable_prefix());
    assert_eq!(
        restored.last_event_id(),
        Some(books.sim.rt.journal.durable_digest())
    );
    restored
}

// Both strategies reached the writer before either ACK. Read the direct
// response back from the acknowledged mock Journal, never from an alias.
fn attribute(books: &mut Books, index: usize, id: i64, remaining: usize) {
    let image = books.sim.rt.core().compact_recovery_image().unwrap();
    let ledger = books.sim.rt.core().ledger().to_state_json();
    let offset = books.sim.recorded_appends.as_ref().unwrap().len();
    let mut ack = accepted_venue_report(&mut books.sim, &books.bids[index]);
    ack.venue_order_id = id.to_string();
    ack.provenance = myrmeon_core::oms::CONTROLLED_SPOT_PLACEMENT.into();
    ack.time.ticks_ns = books.bids_ms * 1_000_000;
    report(&mut books.sim, ack.clone());
    let prefix = replay_suffix(books, image.clone(), offset);
    let receipts: Vec<_> = books.sim.recorded_appends.as_ref().unwrap()[offset..]
        .iter()
        .filter_map(|e| e.payload.get("report"))
        .map(|r| VenueReport::from_json(r).unwrap())
        .collect();
    assert_eq!(receipts, [ack]);
    assert_eq!(prefix.external_order_obligations().len(), remaining + 1);
    let mut scan = bids(books, &[B, A, MANUAL], &[A, B]).scan;
    let at = prefix
        .last_spot_inventory()
        .unwrap()
        .int_field("observed_at_ms")
        .unwrap()
        + 1;
    scan.wallet = scan.wallet.set("updateTime", Json::int(at));
    scan.after = Some(scan.wallet.clone());
    scan.pages[0].observed_ms = at;
    let rt = &mut books.sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    assert!(rt
        .core_mut()
        .reconcile_spot_placements(&scan, &receipts, &logical, &mono)
        .unwrap());
    flush_core_events(rt);
    settle_journal(&mut books.sim);
    let mut restored = replay_suffix(books, image, offset);
    assert!(!restored
        .reconcile_spot_placements(&scan, &receipts, &logical, &mono)
        .unwrap());
    assert!(restored.drain_events().is_empty());
    assert_eq!(restored.ledger().to_state_json(), ledger);
    assert_eq!(restored.external_order_obligations().len(), remaining);
    assert!(restored.external_order_obligations().any(|r| r
        .get("native_key")
        .unwrap()
        .str_field("native_id")
        == Ok("703")));
    let projection = restored.last_spot_inventory().unwrap();
    let usdt = projection.get("resources").unwrap().get("USDT").unwrap();
    assert_eq!(
        usdt.str_field("effective_hold"),
        Ok(if remaining == 2 { "40.04" } else { "30.03" })
    );
    assert_eq!(usdt.get("usable"), Some(&Json::Null));
    assert!(restored.capital_domain_uncertain());
    for bid in &books.bids {
        let book = restored.ledger().strategy(&bid.strategy_instance).unwrap();
        let quote = AssetId::new("USDT").unwrap();
        assert_eq!(book.assets.balance(&quote).reserved, cash("10.01"));
        assert_eq!(book.assets.balance(&quote).free, cash("19.99"));
    }
    books.assert_receipts(None);
}

#[test]
fn rc3_placement_both_books_retire_only_their_own_mirrored_bid_in_either_order() {
    for pair in [[(0, A), (1, B)], [(1, B), (0, A)]] {
        let mut books = observe(&[MANUAL, B, A], &[], &[A, B]);
        for (i, (index, id)) in pair.into_iter().enumerate() {
            attribute(&mut books, index, id, 2 - i);
        }
    }
}

#[test]
fn rc3_confirmed_partial_cancel_and_late_fee_leave_the_other_bid_unknown() {
    exercise_partial(false);
}

#[test]
fn rc3_placement_partial_cancel_and_late_fee_preserve_sibling_and_manual_bid() {
    exercise_partial(true);
}

fn exercise_partial(delayed: bool) {
    for (index, id) in [(0, A), (1, B)] {
        let mut books = if delayed {
            let mut pending = observe(&[MANUAL, B, A], &[], &[A, B]);
            attribute(&mut pending, index, id, 2);
            pending
        } else {
            observe(&[MANUAL, B, A], &[id], &[id])
        };
        let bid = &books.bids[index];
        let sibling = &books.bids[1 - index];
        let unchanged = |core: &EconomicCore| {
            let order = core.order(&sibling.logical_order_id).unwrap();
            let book = core.ledger().strategy(&sibling.strategy_instance).unwrap();
            let external: Vec<_> = core.external_order_obligations().cloned().collect();
            assert_eq!(external.len(), 2);
            (order.to_state_json(), book.to_state_json(), external)
        };
        let initial = unchanged(books.sim.rt.core());
        let image = books.sim.rt.core().recovery_image().unwrap();
        let offset = books.sim.recorded_appends.as_ref().unwrap().len();
        let mut fill = accepted_venue_report(&mut books.sim, bid);
        fill.kind = VenueReportKind::PartiallyFilled;
        fill.venue_order_id = id.to_string();
        fill.native_trade_id = Some("801".into());
        fill.qty = Qty::parse("0.05").unwrap();
        fill.fee = cash("0.005");
        report(&mut books.sim, fill.clone());
        let partial = books.sim.rt.core().semantic_digest();
        report(&mut books.sim, fill.clone());
        assert_eq!(books.sim.rt.core().semantic_digest(), partial);
        let first = replay_suffix(&books, image, offset);
        assert_trade(&first, bid, &fill.venue_order_id, false);
        assert_eq!(unchanged(&first), initial);

        let image = first.recovery_image().unwrap();
        let offset = books.sim.recorded_appends.as_ref().unwrap().len();
        let mut cancel = accepted_venue_report(&mut books.sim, bid);
        cancel.kind = VenueReportKind::Canceled;
        cancel.venue_order_id = id.to_string();
        cancel.qty = fill.qty;
        report(&mut books.sim, cancel.clone());
        assert_trade(books.sim.rt.core(), bid, &fill.venue_order_id, true);
        assert_eq!(unchanged(books.sim.rt.core()), initial);

        let rt = &mut books.sim.rt;
        let ledger = rt.core().ledger().to_state_json();
        let statement = confirmation(rt.core(), &fill, bid.strategy_instance.as_str());
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let problems = rt
            .core_mut()
            .reconcile_account_witness(&statement, &logical, &mono)
            .unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        flush_core_events(rt);
        settle_journal(&mut books.sim);
        let events = &books.sim.recorded_appends.as_ref().unwrap()[offset..];
        assert_eq!(
            events
                .iter()
                .filter(|e| e.payload.str_field("disposition") == Ok("ACCOUNT_SETTLEMENT"))
                .count(),
            1
        );
        let mut second = replay_suffix(&books, image, offset);
        assert_trade(&second, bid, &fill.venue_order_id, true);
        assert_eq!(second.ledger().to_state_json(), ledger);
        assert_eq!(unchanged(&second), initial);

        let digest = second.semantic_digest();
        for repeated in [&fill, &cancel] {
            second.apply_report(repeated, &logical, &mono).unwrap();
        }
        assert!(second
            .reconcile_account_witness(&statement, &logical, &mono)
            .unwrap()
            .is_empty());
        assert_eq!(second.semantic_digest(), digest);
        assert!(second.drain_events().is_empty());
        books.assert_receipts(None);
    }
}
