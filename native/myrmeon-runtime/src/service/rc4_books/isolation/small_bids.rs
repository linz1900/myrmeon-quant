//! RC3 at the original price and quantity. Each fee is exactly 0.000005.
use super::*;

fn small_pair() -> Books {
    let (mut sim, barrier, peer, rx, seed) =
        funded_books_with_minimum(3, cash("200000"), Some(cash("0.005")));
    let purchase_ms = jsonutil::now_ns() / 1_000_000;
    let a = submit_at(&mut sim, "A", 1, Side::Buy, "0.001", "5");
    handoff(&mut sim, &rx, &a);
    let b = submit_at(&mut sim, "B", 2, Side::Buy, "0.001", "5");
    handoff(&mut sim, &rx, &b);
    let bids_ms = jsonutil::now_ns() / 1_000_000;
    assert_ne!(a.client_order_id, b.client_order_id);
    for order in [&a, &b] {
        let mut lost = accepted_venue_report(&mut sim, order);
        lost.kind = VenueReportKind::Unknown;
        lost.venue_order_id.clear();
        report(&mut sim, lost);
    }
    Books {
        sim,
        barrier,
        peer,
        rx,
        seed,
        bids: [a, b],
        purchase_ms,
        bids_ms,
    }
}

#[test]
fn rc3_small_bids_account_for_every_fee_without_lending_the_other_book_cash() {
    for known in [false, true] {
        for visible in [&[701_i64][..], &[702], &[701, 702], &[703, 702, 701]] {
            let mut books = small_pair();
            let mut bound = 0;
            if known {
                for (order, id) in books.bids.iter().zip([701_i64, 702]) {
                    if visible.contains(&id) {
                        let mut ack = accepted_venue_report(&mut books.sim, order);
                        ack.venue_order_id = id.to_string();
                        report(&mut books.sim, ack);
                        bound += 1;
                    }
                }
            }
            prepare_inventory_epoch(&mut books.sim);
            let mut scan = VenueCut::read(&books).scan;
            let row = scan.pages[0].orders[0].clone();
            assert_eq!(row.str_field("price"), Ok("0.001"));
            assert_eq!(row.str_field("origQty"), Ok("5"));
            scan.pages[0].orders = visible
                .iter()
                .map(|&id| {
                    let mut entry = row.clone().set("orderId", Json::int(id));
                    if known && id != 703 {
                        entry = entry.set(
                            "clientOrderId",
                            Json::str(books.bids[(id - 701) as usize].client_order_id.as_str()),
                        );
                    }
                    entry
                })
                .collect();
            let n = visible.len();
            let balance = Json::object()
                .set("asset", Json::str("USDT"))
                .set(
                    "free",
                    Json::str(["", "9989.985", "9989.98", "9989.975"][n]),
                )
                .set("locked", Json::str(["", "0.005", "0.01", "0.015"][n]));
            let mut balances = scan
                .wallet
                .get("balances")
                .unwrap()
                .as_array()
                .unwrap()
                .to_vec();
            assert_eq!(balances[0].str_field("asset"), Ok("USDT"));
            balances[0] = balance;
            scan.wallet = scan
                .wallet
                .set("balances", Json::array(balances))
                .set("openOrderCount", Json::int(n as i64));
            scan.after = Some(scan.wallet.clone());
            let rt = &mut books.sim.rt;
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            let before = rt.core().ledger().to_state_json();
            assert!(rt
                .core_mut()
                .observe_spot_inventory(&scan, &logical, &mono)
                .unwrap());
            flush_core_events(rt);
            settle_journal(&mut books.sim);
            let core = books.sim.rt.core();
            assert_eq!(before, core.ledger().to_state_json());
            let quote = AssetId::new("USDT").unwrap();
            for order in &books.bids {
                let book = core.ledger().strategy(&order.strategy_instance).unwrap();
                let funds = book.assets.balance(&quote);
                assert_eq!(funds.free, cash("29.994995"));
                assert_eq!(funds.reserved, cash("0.005005"));
                assert_eq!(book.fees_paid, Cash::ZERO);
                assert!(book.lots.is_empty());
            }
            let extra = n - bound;
            assert_eq!(core.external_order_obligations().len(), extra);
            let view = core.spot_inventory().unwrap();
            let usdt = view.get("resources").unwrap().get("USDT").unwrap();
            assert_eq!(usdt.str_field("local_reserved"), Ok("0.01001"));
            assert_eq!(
                usdt.str_field("external_fee"),
                Ok(["0", "0.000005", "0.00001", "0.000015"][extra])
            );
            assert_eq!(
                usdt.str_field("effective_hold"),
                Ok(["0.01001", "0.015015", "0.02002", "0.025025"][extra])
            );
            assert_eq!(books.peer.first_bytes(), 3);
        }
    }
}

// Preserve the original fixture limit independently of the small-notional controls.
#[test]
fn rc3_default_minimum_rejects_small_bid_before_handoff() {
    let (mut sim, _, peer, _rx, _) = funded_books();
    assert_eq!(sim.rt.config.limits.min_order_notional, cash("1"));
    let receipt = decision_at(&mut sim, "A", 1, Side::Buy, "0.001", "5");
    assert_eq!(
        receipt.disposition,
        Disposition::Rejected {
            code: "RISK_LIMIT".into()
        }
    );
    assert!(receipt.order_refs.is_empty());
    assert_eq!(peer.first_bytes(), 1);
}
