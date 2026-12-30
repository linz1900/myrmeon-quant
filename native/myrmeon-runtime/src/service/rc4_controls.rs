//! RC4 resource dependency control within one managed personal book.
//! This does not authorize a second book across an unresolved ownership fence.

use super::*;
use myrmeon_core::fixed::Bps;

fn external_bid(fee_bps: i64) -> Snapshot {
    let mut cut = observation(
        Cash::parse("6").unwrap(),
        Cash::parse("5").unwrap(),
        Cash::parse("10000").unwrap(),
    );
    cut.pm_set_fee_policy(Bps::new(fee_bps).unwrap(), &format!("maker-{fee_bps}"))
        .unwrap();
    let row = wallet_claim_row("outside", "BUY", "19900", "0", "0.5");
    cut.pm_open_order(CLAIM, "outside", &row).unwrap();
    cut
}

// A failed assertion while parked must still let both workers shut down.
struct Release<'a>(&'a BoundaryBarrier);
impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[test]
fn rc4_external_maker_fee_change_blocks_queued_buy_but_allows_other_token_sale() {
    let mut sim = v09_fixture(true);
    let barrier = BoundaryBarrier::armed();
    let peer = Arc::new(ProbeVenue::default());
    let rx = install_probe_gateway(&mut sim, barrier.clone(), peer.clone(), 2);
    let read = install_watch(&mut sim, external_bid(1));
    let initial = resource_summary(&sim).unwrap();
    assert_eq!(
        initial
            .get("external_fee_bounds")
            .unwrap()
            .str_field("pUSD"),
        Ok("0.995")
    );
    let buy = claim_order(&mut sim, 0, CLAIM, Side::Buy, "10");
    let sale = claim_order(&mut sim, 1, NO, Side::Sell, "5");
    let timeout = Duration::from_secs(5);
    let guard = Release(&barrier);
    let now = sim.rt.authority.now().ticks_ns;
    for order in [&buy, &sale] {
        assert!(protection::final_write_ready(&sim.rt, order, now));
        assert_eq!(
            sim.rt
                .gateway
                .submit_personal_order(order.clone(), None, now),
            SubmitAttemptOutcome::PendingHandoff
        );
    }
    assert!(barrier.wait_entered(2, timeout));
    assert_eq!(peer.send_calls(), 2);
    assert_eq!(peer.first_bytes(), 0);

    // Gross pUSD and the outside bid are unchanged. Raising the maker bound
    // from 0.995 to 49.75 reduces remaining quote room from 49.005 to 0.25.
    assert!(buy.reserved_cash > Cash::parse("0.25").unwrap());
    assert!(buy.reserved_cash <= Cash::parse("49.005").unwrap());
    read.publish(external_bid(50));
    tick_until(&mut sim, "revised external maker bound", |s| {
        watch_matched(s)
            && resource_summary(s).is_some_and(|view| {
                view.get("external_fee_bounds")
                    .is_some_and(|fees| fees.str_field("pUSD") == Ok("49.75"))
            })
    });
    let view = resource_summary(&sim).unwrap();
    assert_eq!(view.int_field("external_count"), Ok(1));
    assert_eq!(view.str_field("external_owner"), Ok("EXTERNAL"));
    assert_eq!(
        view.get("external_holds").unwrap().str_field("pUSD"),
        Ok("9950")
    );
    assert_eq!(resource_generation(&sim), Some(buy.auth_generation));
    assert_eq!(shortage(&sim, "pUSD"), None);
    let now = sim.rt.authority.now().ticks_ns;
    assert!(!protection::final_write_ready(&sim.rt, &buy, now));
    assert!(protection::final_write_ready(&sim.rt, &sale, now));
    drop(guard);

    let facts = collect_facts(&rx, timeout, |facts| facts.len() == 3);
    let refusal = facts
        .iter()
        .find(|f| f.logical_order_id == buy.logical_order_id)
        .unwrap();
    assert_eq!(refusal.kind, TransportKind::ProvenNotSent);
    assert_eq!(
        refusal.wire_digest,
        NotSentReason::RiskRestricted.wire_digest()
    );
    assert_eq!(
        count_kind(&facts, sale.logical_order_id, TransportKind::WriterStarted),
        1
    );
    assert_eq!(
        count_kind(&facts, sale.logical_order_id, TransportKind::HandedOff),
        1
    );
    assert_eq!(peer.first_bytes(), 1);
    assert_eq!(peer.write_ids(), vec![sale.logical_order_id.hex()]);
    for fact in &facts {
        route_fact(&mut sim, fact);
    }
    assert!(sim
        .rt
        .core()
        .order(&buy.logical_order_id)
        .unwrap()
        .reserved_cash
        .is_zero());
    assert_eq!(
        sim.rt
            .core()
            .order(&sale.logical_order_id)
            .unwrap()
            .reserved_qty,
        Cash::parse("5").unwrap()
    );
}

// Two real Core reservations share the same quote. The second is booked
// after the first writer parks. An outside bid then consumes exactly the
// remainder or one additional cash unit, without changing either order.
#[test]
fn rc4_competing_claim_bids_require_combined_room_at_first_write() {
    for short in [false, true] {
        let mut sim = v09_fixture(true);
        let barrier = BoundaryBarrier::armed();
        let peer = Arc::new(ProbeVenue::default());
        let rx = install_probe_gateway(&mut sim, barrier.clone(), peer.clone(), 2);
        let wallet = Cash::parse("10000").unwrap();
        let sample = || observation(Cash::parse("6").unwrap(), Cash::parse("5").unwrap(), wallet);
        let read = install_watch(&mut sim, sample());
        let guard = Release(&barrier);
        let timeout = Duration::from_secs(5);
        let mut orders = Vec::new();
        for (slot, symbol) in [(0, CLAIM), (1, NO)] {
            let order = claim_order(&mut sim, slot, symbol, Side::Buy, "10");
            let now = sim.rt.authority.now().ticks_ns;
            assert!(protection::final_write_ready(&sim.rt, &order, now));
            assert_eq!(
                sim.rt
                    .gateway
                    .submit_personal_order(order.clone(), None, now),
                SubmitAttemptOutcome::PendingHandoff
            );
            orders.push(order);
            assert!(barrier.wait_entered(orders.len(), timeout));
        }
        assert_eq!(peer.send_calls(), 2);
        assert_eq!(peer.first_bytes(), 0);
        let held = orders[0].reserved_cash;
        assert!(held.is_positive());
        assert_eq!(orders[1].reserved_cash, held);
        let combined = held.checked_add(held).unwrap();
        let unit = Cash::parse("0.00000001").unwrap();
        let remaining = if short {
            combined.checked_sub(unit).unwrap()
        } else {
            combined
        };
        assert!(remaining > held);
        let external = wallet.checked_sub(remaining).unwrap();
        let mut next = sample();
        next.pm_set_fee_policy(Bps::new(0).unwrap(), "controlled-zero-maker")
            .unwrap();
        let size = external.checked_add(external).unwrap().to_canonical();
        let row = wallet_claim_row("outside", "BUY", &size, "0", "0.5");
        next.pm_open_order(CLAIM, "outside", &row).unwrap();
        read.publish(next);
        tick_until(&mut sim, "competing pUSD bid", |s| {
            watch_matched(s)
                && resource_summary(s).is_some_and(|v| v.int_field("external_count") == Ok(1))
        });
        let view = resource_summary(&sim).unwrap();
        assert_eq!(
            view.get("external_holds")
                .unwrap()
                .str_field("pUSD")
                .unwrap(),
            external.to_canonical()
        );
        let rows = view.get("unreflected").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(shortage(&sim, "pUSD"), None);
        let now = sim.rt.authority.now().ticks_ns;
        for order in &orders {
            let id = order.logical_order_id.hex();
            let local = rows
                .iter()
                .find(|r| r.str_field("order_id") == Ok(id.as_str()))
                .unwrap();
            assert_eq!(local.str_field("asset"), Ok("pUSD"));
            assert_eq!(local.str_field("worst").unwrap(), held.to_canonical());
            assert_eq!(local.bool_field("reflected"), Ok(false));
            assert_eq!(resource_generation(&sim), Some(order.auth_generation));
            assert_eq!(protection::final_write_ready(&sim.rt, order, now), !short);
        }
        drop(guard);
        let facts = collect_facts(&rx, timeout, |f| f.len() == if short { 2 } else { 4 });
        let mut expected = Vec::new();
        for order in &orders {
            let id = order.logical_order_id;
            if short {
                assert_eq!(count_kind(&facts, id, TransportKind::ProvenNotSent), 1);
                let refusal = facts.iter().find(|f| f.logical_order_id == id).unwrap();
                assert_eq!(
                    refusal.wire_digest,
                    NotSentReason::RiskRestricted.wire_digest()
                );
            } else {
                assert_eq!(count_kind(&facts, id, TransportKind::WriterStarted), 1);
                assert_eq!(count_kind(&facts, id, TransportKind::HandedOff), 1);
                expected.push(id.hex());
            }
        }
        let mut writes = peer.write_ids();
        writes.sort();
        expected.sort();
        assert_eq!(writes, expected);
        assert_eq!(peer.first_bytes(), expected.len());
        for fact in &facts {
            route_fact(&mut sim, fact);
        }
        for order in &orders {
            let live = sim.rt.core().order(&order.logical_order_id).unwrap();
            assert_eq!(live.reserved_cash, if short { Cash::ZERO } else { held });
            assert_eq!(live.handed_off, !short);
        }
        assert_eq!(sim.rt.journal.durable_prefix(), sim.rt.core().seq());
        println!(
            "Claims held={} outside={} room={} writes={} facts={}",
            combined.to_canonical(),
            external.to_canonical(),
            remaining.to_canonical(),
            writes.len(),
            facts_json(&facts).canonical_string()
        );
    }
}
