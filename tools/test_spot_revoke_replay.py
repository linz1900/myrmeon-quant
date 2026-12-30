"""Pure controls for the observer after the original grant was revoked."""
from copy import deepcopy
import json
from unittest import TestCase, main
from unittest.mock import Mock

from check_desk_receipt_replay import archive_inputs
from spot_archive_custody import IDENTITY, Retained, canonical, commitment, digest, revoke_boundary
from spot_revoke_replay import CAPITAL_FAULTS, CUSTODY_FAULTS, changed_revoke
from test_desk_receipt_replay import fixture


def revoked_fixture():
    retained, opens = fixture(4)
    funding = retained["funding"]
    funding["schema"] = "myrmeon-spot-funding/2"
    links = funding["links"]
    for i, link in enumerate(links, 1):
        event = link["body"]["event"]
        event["financial_revision"] = i * 10
        event["sequence"] = i * 10
        if i <= 3:
            event["payload"] = dict(command=dict(action="AUTHORIZE" if i == 1 else "ALLOCATE"))
    for row in retained["origins"]:
        row["admission_revision"] = int(row["capital_head"]) * 10 + 1
        row["ack"]["time"] = dict(ticks_ns=(int(row["ack"]["venue_order_id"]) - 100) * 10_000_000)
    command = dict(action="REVOKE", grant_id="desk-test", grant_generation=1, command_id="revoke-after-manual")
    effect = dict(source_book="desk-tickets", credits=[], net_inflow_by_strategy={},
                  affected_allocations=[], remaining_principal="1700")
    payload = dict(schema="myrmeon-capital-management/6", account="synthetic", venue="binance",
                   product="SPOT", settlement_asset="USDT", command=command, authority_time_ms=50, effect=effect)
    identity = dict(schema="myrmeon-domain-event/2", stream_epoch=1, sequence=70, domain_id="test",
                    type="CAPITAL_MANAGEMENT_INSTALLED", order_ref=None, attempt_ref=None, fill_ref=None,
                    financial_revision=70, payload_digest=digest(payload))
    event = dict(identity, payload=payload, event_id=digest(identity), logical_run="run", auth_generation=1)
    receipt = dict(command_id=command["command_id"], command_digest=digest(command),
                   epoch=1, sequence=70, event_id=event["event_id"], effect=deepcopy(effect))
    last = dict(schema="myrmeon-spot-capital-link/1", previous=funding["head"], event=event, receipt=receipt)
    links.append(dict(pin=digest(last), body=last))
    funding["head"] = links[-1]["pin"]
    retained["events"] = [dict(sequence=i) for i in range(1, 70)] + [event]
    mark = dict(kind="JOURNAL", epoch=1, sequence=70, event=event["event_id"], journal=digest(retained["events"]))
    path = Mock()
    path.read_bytes.return_value = canonical(retained).encode()
    witness = Retained(path, digest(retained), canonical(mark), commitment(mark, funding, retained["origins"]))
    archive, cuts, opening = archive_inputs(retained, opens)
    return witness.compare_closed(retained["events"], final=True), archive, cuts, opening


class RevokeTests(TestCase):
    def test_no_book_attribution_until_after_fee(self):
        from desk_receipt_fills import expected_resources

        witness, original, initial, _ = revoked_fixture()
        archive, cuts, _ = archive_inputs(witness.read(), initial[0]["opens"], deferred=True)
        self.assertEqual(json.loads(witness.launch(archive, cuts))["archive"], digest(archive))
        expected = original["cuts"][-1]
        self.assertEqual(archive["funding"], original["funding"])
        self.assertEqual(archive["cuts"][-1]["orders"], expected["orders"])
        # Moving the four disclosures shifts execution by 4 ms. Lot at_ns
        # belongs to the ledger digest even when both trades cost the same.
        original_trades = initial[-1]["statement"]["symbols"]["BTCUSDT"]["myTrades"]
        actual_trades = cuts[-1]["statement"]["symbols"]["BTCUSDT"]["myTrades"]
        self.assertEqual(actual_trades, [dict(t, time=t["time"] - 4) for t in original_trades])
        self.assertNotEqual(archive["cuts"][-1]["ledger"], expected["ledger"])
        history = [row["statement"]["symbols"]["BTCUSDT"] for row in cuts[2:]]
        self.assertEqual(["PARTIALLY_FILLED", "CANCELED"], [s["allOrders"][2]["status"] for s in history[:2]])
        self.assertTrue(history[1]["myTrades"][1]["commissionPending"])
        self.assertEqual(history[2]["myTrades"][1]["commission"], "0.00206")
        self.assertTrue(all(row == history[2] for row in history[3:]))
        for cut, n in zip(archive["cuts"], [0, 0, 0, 0, 0, 1, 2, 3, 4, 4], strict=True):
            seq = cut["sequence"]
            self.assertEqual(cut["origins"], expected["origins"][:n])
            if seq < 10:
                self.assertEqual(cut["ledger"], original["cuts"][0]["ledger"])
            hold = "26.27625" if seq < 3 else "24.17415" if seq < 10 else "15.76575"
            self.assertEqual(expected_resources(seq, 5, 4, deferred=True)["effective_hold"], hold)

    def test_cash_and_admission_heads_precede_revocation(self):
        witness, archive, cuts, opening = revoked_fixture()
        proof = json.loads(witness.launch(archive, cuts))
        self.assertEqual(proof["archive"], digest(archive))
        self.assertEqual(10, len(cuts))
        self.assertEqual(51, cuts[0]["wallet"]["updateTime"])
        self.assertEqual({"A": "800", "B": "400", "desk-tickets": "8700", "C": "100"},
                         {book: row["cash"] for book, row in opening["books"].items()})
        self.assertEqual(["4", "3", "5", "6"], [r["body"]["capital_head"] for r in archive["cuts"][-1]["origins"]])
        self.assertEqual([102, 103], [o["orderId"] for o in archive["cuts"][-1]["orders"]])
        self.assertEqual([101, 104, 105], [o["orderId"] for o in cuts[-1]["opens"]])

    def test_tied_wallet_or_trade_fails_even_with_new_cut_pin(self):
        for wallet in (True, False):
            witness, archive, cuts, _ = revoked_fixture()
            if wallet:
                cuts[0]["wallet"]["updateTime"] = 50
                archive["cuts"][0]["wallet"] = digest(cuts[0]["wallet"])
            else:
                cuts[6]["statement"]["symbols"]["BTCUSDT"]["myTrades"][0]["time"] = 50
                archive["cuts"][6]["history"] = digest(cuts[6]["statement"])
            with self.subTest(wallet=wallet), self.assertRaisesRegex(AssertionError, "does not follow revocation"):
                witness.launch(archive, cuts)

    def test_mutations_recompute_local_pins_without_replacing_the_original_seal(self):
        witness, archive, cuts, _ = revoked_fixture()
        original = digest(archive)
        seen = set()
        for fault in CAPITAL_FAULTS + CUSTODY_FAULTS:
            with self.subTest(fault=fault):
                altered = changed_revoke(archive, fault)
                funding = altered["funding"]["body"]
                links = funding["links"]
                self.assertEqual(digest(funding), altered["funding"]["pin"])
                self.assertEqual(links[-1]["pin"], funding["head"])
                if fault != "deleted revoke":
                    last = links[-1]["body"]
                    event = last["event"]
                    command = event["payload"]["command"]
                    self.assertEqual(digest(last), funding["head"])
                    self.assertEqual(digest(event["payload"]), event["payload_digest"])
                    self.assertEqual(digest({k: event[k] for k in IDENTITY}), event["event_id"])
                    self.assertEqual(last["receipt"], dict(command_id=command["command_id"],
                                     command_digest=digest(command), epoch=1, sequence=event["sequence"],
                                     event_id=event["event_id"], effect=event["payload"]["effect"]))
                final = altered["cuts"][-1]["origins"]
                for cut in altered["cuts"]:
                    self.assertEqual(cut["origins"], final[:len(cut["origins"])])
                    self.assertTrue(all(r["pin"] == digest(r["body"]) for r in cut["origins"]))
                with self.assertRaisesRegex(AssertionError, "pre-loss custody"):
                    witness.launch(altered, cuts)
                if fault in ("ACK at revoke", "ACK after revoke", "admission at revoke",
                             "admission on revoked head", "missing late ACK", "skipped C"):
                    with self.assertRaises(AssertionError):
                        revoke_boundary(funding, [r["body"] for r in final])
                seen.add(digest(altered))
        self.assertEqual(12, len(seen))
        self.assertNotIn(original, seen)
        self.assertEqual(original, digest(archive))


if __name__ == "__main__":
    main()
