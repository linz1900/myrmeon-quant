"""Pure checks of the retained Spot receipt replay oracle. No processes or database."""
from threading import Lock
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from check_desk_receipt_replay import archive_inputs, check_holds, venue_rows
from desk_receipt_fills import expected_resources


def fixture(count, *, allocate=True, lost_fourth=False):
    peer = SimpleNamespace(lock=Lock(), orders={})
    terms = dict(type="LIMIT", timeInForce="GTC", symbol="BTCUSDT", origQty="0.05", price="105",
                 side="BUY", status="NEW", executedQty="0")
    records = []
    placements = 4 if lost_fourth else max(3, count)
    for i, name in enumerate(("mixed-manual", "A", "B", "late-manual")[:placements], 1):
        native = 100 + i
        peer.orders[name] = (dict(terms, orderId=native, clientOrderId=name, transactTime=i * 10), [])
        if i > count:
            continue
        owner = (dict(kind="STRATEGY", book=name) if name in ("A", "B") else
                 dict(kind="PERSONAL", book="desk-tickets", request_id=name, request=dict(request_id=name)))
        records.append(dict(owner=owner, ack=dict(venue_order_id=str(native), client_order_id=name),
                            capital_head=str(i + 2)))
    opening = dict(books={"A": dict(cash="800"), "B": dict(cash="400"), "desk-tickets": dict(cash="8800", personal=True)},
                   capital_head="3", total="10000", quote="USDT")
    activate = dict(command=dict(action="ACTIVATE_CONTRACT"))
    links = [dict(pin=str(i), body=dict(event=dict(payload=activate))) for i in range(1, 6)]
    if allocate:
        command = dict(action="ALLOCATE", command_id="after-placement-c", allocation_id="c", task_id="trend",
                       strategy_id="C", amount="100", allow_additional_principal=False,
                       grant_id="desk-test", grant_generation=1)
        effect = dict(desk_free_after_ack="8694.74475", credits=[dict(book="C", amount="100")],
                      net_inflow_by_strategy=dict(C="100"), committed_principal="1300", remaining_principal="1700")
        change = dict(command=command, effect=effect, authority_time_ms=35)
        links.append(dict(pin="6", body=dict(event=dict(payload=change))))
    funding = dict(opening=dict(body=opening), links=links, head=links[-1]["pin"])
    # Deliberately vary retention order independently of native and discovery order.
    return dict(funding=funding, origins=records[::-1]), venue_rows(peer, late_manual=placements == 4)


class DeskReceiptTests(unittest.TestCase):
    def test_existing_windows_with_and_without_b(self):
        for count, allocated, size in ((2, False, 4), (3, False, 9), (3, True, 9)):
            with self.subTest(count=count, allocated=allocated):
                retained, opens = fixture(count, allocate=allocated)
                archive, cuts, opening = archive_inputs(retained, opens)
                self.assertEqual(size, len(cuts))
                self.assertEqual(allocated, "C" in opening["books"])
                self.assertEqual("21.021", expected_resources(4, 4, count)["effective_hold"])
                if count == 3:
                    self.assertEqual("SETTLE", archive["cuts"][-1]["action"])
                    self.assertEqual("10.5105", expected_resources(9, 4, count)["effective_hold"])
                else:
                    self.assertTrue(all(not c["orders"] for c in archive["cuts"]))

    def test_two_desk_tickets_discovered_individually_before_fills(self):
        retained, opens = fixture(4)
        archive, cuts, opening = archive_inputs(retained, opens)
        self.assertEqual("8700", opening["books"]["desk-tickets"]["cash"])
        self.assertEqual(dict(opens[3], orderId=105), opens[4])
        inputs = archive["cuts"]
        self.assertEqual(10, len(inputs))
        self.assertEqual(1, len({c["ledger"] for c in inputs[:-1]}))
        self.assertNotEqual(inputs[-2]["ledger"], inputs[-1]["ledger"])
        for seq, (event, cut) in enumerate(zip(inputs, cuts, strict=True), 1):
            ids = [r["body"]["ack"]["venue_order_id"] for r in event["origins"]]
            self.assertEqual(["102", "101", "103", "104"][:max(0, seq - 2)], ids)
            self.assertEqual([102, 103] if seq == 10 else [], [r["orderId"] for r in event["orders"]])
            wallet = cut["wallet"]
            expected = expected_resources(seq, 5, 4)
            self.assertEqual("26.27625" if seq <= 6 else "24.17415" if seq < 10 else "15.76575",
                             expected["effective_hold"])
            self.assertEqual(dict(asset="USDT", free=expected["venue_free"], locked=expected["venue_locked"]),
                             wallet["balances"][0])
            if seq >= 7:
                history = cut["statement"]["symbols"]["BTCUSDT"]
                trades = [(r["orderId"], r["qty"], r["commission"]) for r in history["myTrades"]]
                self.assertEqual([(102, "0.05", "0.0052"), (103, "0.02", "0" if seq < 9 else "0.00206")], trades)
                self.assertEqual([101, 103, 104, 105] if seq == 7 else [101, 104, 105],
                                 [r["orderId"] for r in cut["opens"]])

    def test_missing_fourth_ack_preserves_both_native_bids_without_a_discovery_cut(self):
        retained, opens = fixture(3, lost_fourth=True)
        archive, cuts, opening = archive_inputs(retained, opens)
        self.assertEqual({"cash": "100"}, opening["books"]["C"])
        self.assertEqual("8700", opening["books"]["desk-tickets"]["cash"])
        self.assertEqual(9, len(cuts))
        self.assertEqual(5, len(opens))
        self.assertEqual(dict(opens[3], orderId=105), opens[4])
        self.assertEqual(1, len({c["ledger"] for c in archive["cuts"][:-1]}))
        self.assertNotEqual(archive["cuts"][-2]["ledger"], archive["cuts"][-1]["ledger"])
        for seq, (event, cut) in enumerate(zip(archive["cuts"], cuts, strict=True), 1):
            ids = [r["body"]["ack"]["venue_order_id"] for r in event["origins"]]
            self.assertEqual(["102", "101", "103"][:max(0, seq - 2)], ids)
            self.assertEqual([102, 103] if seq == 9 else [], [r["orderId"] for r in event["orders"]])
            self.assertEqual(opens[-2:], cut["opens"][-2:])
            quote = expected_resources(seq, 5, 3)
            self.assertEqual("26.27625" if seq <= 5 else "24.17415" if seq < 9 else "15.76575",
                             quote["effective_hold"])
            self.assertEqual(dict(asset="USDT", free=quote["venue_free"], locked=quote["venue_locked"]),
                             cut["wallet"]["balances"][0])
            if seq >= 2:
                trades = cut["statement"]["symbols"]["BTCUSDT"]["myTrades"]
                self.assertEqual([] if seq <= 5 else [(102, "0.0052"), (103, "0" if seq < 8 else "0.00206")],
                                 [(r["orderId"], r["commission"]) for r in trades])
        self.assertEqual([101, 104, 105], [r["orderId"] for r in cuts[-1]["opens"]])

    def test_wrong_late_ack_and_duplicated_request_are_rejected(self):
        retained, opens = fixture(4)
        late = retained["origins"][0]
        for row, changes in ((late["ack"], dict(venue_order_id="105")), (late["ack"], dict(venue_order_id="101")),
                             (late, dict(owner=retained["origins"][-1]["owner"])), (late, dict(capital_head="5"))):
            with self.subTest(changes=changes), patch.dict(row, changes), self.assertRaises(AssertionError):
                archive_inputs(retained, opens)

    def test_alias_does_not_inherit_ownership_or_release_partial_hold(self):
        for count in (3, 4):
            with self.subTest(count=count):
                self.check_partial_report(count)

    def check_partial_report(self, count):
        retained, opens = fixture(count, lost_fourth=count == 3)
        archive, _, _ = archive_inputs(retained, opens)
        cut = archive["cuts"][count + 2]
        rows = []
        fourth = "desk-tickets" if count == 4 else None
        for i, book in enumerate(("desk-tickets", "A", "B", fourth, None), 101):
            key = dict(account="synthetic", native_account_uid=7819, product="SPOT", venue="binance",
                       instrument="BTCUSDT", native_id_type="ORDER_ID", native_id=str(i))
            owner = "EXTERNAL" if book is None else "PERSONAL" if book == "desk-tickets" else "STRATEGY"
            rows.append(dict(native_key=key, book=book, attribution=owner, asset="USDT", principal="5.25",
                             fee_hold="0.00525", required_hold="5.25525"))
        rows[2].update(principal="3.15", fee_hold="0.00315", required_hold="3.15315")
        quote = expected_resources(count + 3, 5, count)
        report = dict(spot_responsibilities=rows, external_order_count=5, resources=dict(USDT=quote),
                      ledger_digest=cut["ledger"], liability_recovered=False, can_recheck_personal=False,
                      narrow_personal_recovery_eligible=False)
        check_holds(report, cut, opens, count)
        for row, changes in ((rows[-1], dict(book="desk-tickets", attribution="PERSONAL")),
                             (rows[-2], dict(book="desk-tickets", attribution="PERSONAL") if count == 3
                              else dict(book=None, attribution="EXTERNAL")),
                             (rows[2], dict(required_hold="0")), (quote, dict(local_reserved="5.25525")),
                             (rows[3]["native_key"], dict(native_id="101")), (quote, dict(usable="100"))):
            with self.subTest(changes=changes), patch.dict(row, changes), self.assertRaises(AssertionError):
                check_holds(report, cut, opens, count)


if __name__ == "__main__":
    unittest.main()
