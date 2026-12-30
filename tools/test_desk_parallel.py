"""Negative controls for the simultaneous GTC wire oracle."""
import unittest
from unittest.mock import patch

from types import SimpleNamespace

from check_desk_parallel import (
    ConflictingTradePeer, DualGapPeer, ParallelPeer, _digest, assert_post, assert_trade_query, audit_attempt,
    audit_capital, audit_inventory, audit_receipt, audit_recovery, signed_fields,
)


class WireTests(unittest.TestCase):
    def test_signed_fields_reject_collapsed_or_blank_query_values(self):
        raw = "GET /api/v3/openOrders?timestamp=1&recvWindow=5000"
        entry = dict(raw_request_line=raw, params=dict(timestamp="1", recvWindow="5000"))
        self.assertEqual(set(), signed_fields(entry))
        for extra in ("&timestamp=1", "&symbol="):
            with self.subTest(extra=extra), self.assertRaises(AssertionError):
                signed_fields(dict(entry, raw_request_line=raw + extra))

    def test_post_requires_unmodified_native_terms(self):
        fields = dict(symbol="BTCUSDT", type="LIMIT", timeInForce="GTC", side="BUY", quantity="0.05",
                      price="105", newClientOrderId="controlled", newOrderRespType="FULL")
        entry = dict(raw_request_line="POST /api/v3/order HTTP/1.1", params=fields)
        assert_post(entry, "controlled", "105", "0.05")
        with self.assertRaises(AssertionError):
            assert_post(dict(entry, params=dict(fields, extra="1")), "controlled", "105", "0.05")
        for field in fields:
            incomplete = dict(fields)
            del incomplete[field]
            with self.subTest(field=field), self.assertRaises(AssertionError):
                assert_post(dict(entry, params=incomplete), "controlled", "105", "0.05")

    def test_trade_page_requires_the_first_complete_request(self):
        args = dict(symbol="BTCUSDT", orderId="9002", fromId="0", limit="1000")
        assert_trade_query(args, {"9002"})
        with self.assertRaises(AssertionError):
            assert_trade_query(dict(args, startTime="1"), {"9002"})
        for field, wrong in (("fromId", "1"), ("limit", "10"), ("orderId", "9003"), ("symbol", "ETHUSDT")):
            with self.subTest(field=field), self.assertRaises(AssertionError):
                assert_trade_query(dict(args, **{field: wrong}), {"9002"})


class RecoveryTests(unittest.TestCase):
    def test_unmapped_alias_must_retain_distinct_native_identity(self):
        source = dict(clientOrderId="a", orderId=9002, transactTime=10)
        local = dict(clientOrderId="a", orderId=9002, orderListId=-1, updateTime=10)
        extra = dict(local, orderId=9904, updateTime=11)
        orders = {"a": (source, [])}
        for client, id_ in (("b", 9003), ("manual", 9001)):
            orders[client] = (dict(source, orderId=id_, clientOrderId=client), [])
        peer = SimpleNamespace(orders=orders, extra=extra, observed=11, holdings=lambda: [])
        wallet = dict(uid=7819, accountType="SPOT", updateTime=11, balances=[], makerCommission=10, takerCommission=10,
                      openOrdersComplete=True, nextCursor=None, openOrderCount=4)
        page = dict(cursor=None, next_cursor=None, observed_ms=11,
                    orders=[extra, local, dict(local, clientOrderId="b", orderId=9003),
                            dict(local, clientOrderId="manual", orderId=9001)])
        scan = dict(wallet=wallet, after=wallet, venue="binance", product="SPOT", native_account_uid=7819, pages=[page])
        body = dict(disposition="SPOT_INVENTORY_OBSERVED", schema="myrmeon-spot-unranged-inventory/2",
                    range_event_id=None, previous_inventory_event="0" * 64, scan=scan)
        event = dict(type="RECOVERY_OBSERVED", stream_epoch=3, strategy_instance=None, order_ref=None, payload=body)
        requests = [dict(raw_request_line="GET /api/v3/account?", response=wallet)] * 2
        audit_inventory([event], {"A": "a"}, peer, 3, requests)
        for row, key, value in ((event, "strategy_instance", "A"), (page, "orders", [local] + page["orders"][1:]),
                                (page, "orders", page["orders"][1:]), (wallet, "openOrdersComplete", False)):
            with self.subTest(key=key), patch.dict(row, {key: value}), self.assertRaises(AssertionError):
                audit_inventory([event], {"A": "a"}, peer, 3, requests)

    def test_conflicting_trade_requires_both_clients_and_both_verdicts(self):
        peer = ConflictingTradePeer.__new__(ConflictingTradePeer)
        peer.orders = {"a": (dict(orderId=101, status="CANCELED"), []),
                       "b": (dict(orderId=102, status="FILLED"), []),
                       "m": (dict(orderId=103, status="NEW"), [])}
        clients = {"A": "a", "B": "b"}
        reason = "Binance order or trade identity claimed by multiple orders"
        for epoch, second in ((3, ["22"]), (4, ["22", "34"])):
            trades = {"a": ["22"], "b": second, "m": []}
            rows = [dict(client_order_id=k, venue_order_id=str(peer.orders[k][0]["orderId"]),
                         status="OPEN" if k == "m" else "CONFLICT", native_trade_ids=v,
                         issue=None if k == "m" else reason) for k, v in trades.items()]
            issues = [f"LIABILITY_ORDER: {k}: {detail}" for k in clients.values()
                      for detail in ("CONFLICT: " + reason, "conflicting clients for native order or trade id")]
            proof = dict(expected_order_ids=list(trades), observed_order_ids=list(trades),
                         expected_order_count=3, order_count=3, orders=rows, issues=issues)
            audit_recovery(proof, peer, trades, clients, epoch)
            for i in range(len(issues)):
                with self.subTest(epoch=epoch, missing=i), self.assertRaisesRegex(AssertionError, "issues"):
                    audit_recovery(dict(proof, issues=issues[:i] + issues[i+1:]), peer, trades, clients, epoch)
            for row in rows[:2]:
                with patch.dict(row, status="UNKNOWN"), self.assertRaisesRegex(AssertionError, "status"):
                    audit_recovery(proof, peer, trades, clients, epoch)

    def test_per_order_identity_and_complementary_gaps(self):
        clients = {"A": "a", "B": "b"}
        peer = SimpleNamespace(orders={"a": (dict(orderId=22, status="CANCELED"), []),
                                       "b": (dict(orderId=33, status="FILLED"), []),
                                       "m": (dict(orderId=11, status="NEW"), [])})
        reason = "Binance order or fill history unverified"
        for scenario, gaps, epoch, trades in (
                (ParallelPeer, {"b"}, 3, {"a": ["22"], "b": ["33"], "m": []}),
                (DualGapPeer, {"a", "b"}, 4, {"a": [], "b": ["34"], "m": []}),
                (DualGapPeer, {"a"}, 5, {"a": [], "b": ["33", "34"], "m": []})):
            peer.gaps = scenario.gaps
            orders = [dict(client_order_id=k, venue_order_id=str(peer.orders[k][0]["orderId"]),
                           status="UNKNOWN" if k in gaps else "OPEN" if k == "m" else "TERMINAL",
                           native_trade_ids=v, issue=reason if k in gaps else None) for k, v in trades.items()]
            proof = dict(expected_order_ids=list(trades), observed_order_ids=list(trades), expected_order_count=3,
                         order_count=3, orders=orders, issues=[f"LIABILITY_ORDER: {k}: UNKNOWN: {reason}" for k in gaps])
            audit_recovery(proof, peer, trades, clients, epoch)
            for field, wrong in (("venue_order_id", "33"), ("status", "OPEN"), ("issue", "other"),
                                 ("native_trade_ids", ["34"]), ("client_order_id", "b")):
                bad = dict(proof, orders=[dict(orders[0], **{field: wrong}), *orders[1:]])
                with self.subTest(epoch=epoch, field=field), self.assertRaisesRegex(AssertionError, "recovery"):
                    audit_recovery(bad, peer, trades, clients, epoch)
            with self.assertRaisesRegex(AssertionError, "issues"):
                audit_recovery(dict(proof, issues=["LIABILITY_ORDER: m: UNKNOWN: " + reason]), peer, trades, clients, epoch)


class IdentityTests(unittest.TestCase):
    def test_receipt_and_attempt_cannot_move_to_equal_sibling_order(self):
        key = dict(strategy_id="A")
        order = _digest(dict(schema="myrmeon-order/1", decision=_digest(key), action_index=0,
                             venue="binance", instrument="BTCUSDT", side="BUY"))
        terms = dict(client_order_id="client-a", venue="binance", product="SPOT", instrument="BTCUSDT",
                     native_order=dict(order_type="LIMIT", time_in_force="GTC"), side="BUY", qty="0.05",
                     price="105", reserved_cash="5.25525", reserved_qty="0", auth_generation=1)
        ref = dict(terms, logical_order_id=order, economic_revision=3, domain="fixture", logical_payload_digest="proposal",
                   mode="LIVE_CONTROLLED", strategy_instance="A")
        proposal = dict(decision_key=key, payload_digest="proposal", strategy_instance="A", auth_generation=1)
        receipt = dict(order_refs=[ref], economic_revision=3, decision_key=_digest(key), accepted_cursor=4,
                       disposition=dict(disposition="ACCEPTED"))
        data = dict(orders=[order], receipt=receipt, decision_key=_digest(key), payload_digest="proposal",
                    original_proposal=proposal)
        base = dict(domain_id="fixture", stream_epoch=1, auth_generation=1, strategy_instance="A")
        prior = dict(base, type="DECISION_ACCEPTED", sequence=3, payload=data)
        placed = dict(base, sequence=4, order_ref=order,
                      payload=dict(terms, strategy="A", order_id=order, decision_key=_digest(key)))
        audit_receipt(prior, placed, "A")
        for field, wrong in (("client_order_id", "client-b"), ("logical_order_id", "order-b"),
                             ("strategy_instance", "B"), ("logical_payload_digest", "other")):
            receipt["order_refs"] = [dict(ref, **{field: wrong})]
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, field):
                audit_receipt(prior, placed, "A")
        attempt = _digest(dict(schema="myrmeon-send-attempt/1", order=order, auth_generation=1, writer_attempt=0))
        page = dict(id=order, attempt_id=attempt, client_order_id="client-a")
        facts = [dict(base, type="TRANSPORT_INSTALLED", order_ref=order, sequence=i, attempt_ref=attempt,
                      payload=dict(logical_order_id=order, attempt_id=attempt, kind=kind))
                 for i, kind in enumerate(("WRITER_STARTED", "HANDED_OFF"), 5)]
        ack = dict(type="ORDER_ACKNOWLEDGED", sequence=7, attempt_ref=attempt)
        audit_attempt(placed, [*facts, ack], page)
        for row, field in ((page, "attempt_id"), (facts[0], "attempt_ref"), (facts[1]["payload"], "attempt_id"),
                           (facts[0]["payload"], "logical_order_id"), (ack, "attempt_ref")):
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, field):
                with patch.dict(row, {field: "sibling"}):
                    audit_attempt(placed, [*facts, ack], page)


class CapitalTests(unittest.TestCase):
    def test_full_posting_sequence_and_principal_sources(self):
        binding = dict(grant_id="desk-test", grant_generation=1)
        grant = dict(binding, principal_limit="3000", principal_source=dict(account="fixture"))
        funded = dict(grant=dict(grant, revoked=False))
        commands = {}
        rows = []

        def post(seq, command, remaining, credits, allocations, flows, **extra):
            effect = dict(source_book="desk-tickets", remaining_principal=remaining, credits=credits,
                          affected_allocations=allocations, net_inflow_by_strategy=flows, **extra)
            body = dict(command=command, effect=effect, account="fixture", venue="binance",
                        product="SPOT", settlement_asset="USDT")
            rows.append(dict(sequence=seq, type="CAPITAL_MANAGEMENT_INSTALLED", stream_epoch=1, payload=body))

        post(1, dict(grant, action="AUTHORIZE", command_id="first-grant"), "3000", [], [], {})
        for name, amount, seq, total, remaining, balance in (
                ("A", "800", 2, "800", "2200", "9200"), ("B", "400", 3, "1200", "1800", "8800")):
            book = dict(task_id="trend", strategy_id=name, allocation_id=name.lower())
            allocation = dict(book, principal=amount, principal_sources=dict(initial=amount, added="0",
                                                                              split_in="0", split_out="0"))
            draw = dict(binding, **book, action="ALLOCATE", command_id="draw-" + name.lower(),
                        amount=amount, allow_additional_principal=True)
            post(seq, draw, remaining, [dict(book=name, amount=amount)], [allocation], {name: amount},
                 task_id="trend", task_committed=total, committed_principal=total, desk_free_after_ack=balance)
            commands[name] = dict(binding, action="ACTIVATE_CONTRACT", command_id="activate-" + name.lower(),
                                  contract=dict(contract_id=name, generation=1))
            post(5 if name == "A" else 7, commands[name], "1800", [], [allocation], {name: amount},
                 contract_id=name, contract_generation=1)
        rows.sort(key=lambda r: r["sequence"])
        installs = [dict(sequence=i) for i in (4, 6, 8)]
        audit_capital(rows, funded, commands, installs)
        with self.assertRaisesRegex(AssertionError, "capital commands"):
            audit_capital(rows + [rows[1]], funded, commands, installs)
        draw = rows[1]["payload"]["effect"]
        for row, field, wrong in ((draw, "credits", [dict(book="B", amount="800")]),
                                  (draw, "desk_free_after_ack", "8800"),
                                  (draw["affected_allocations"][0]["principal_sources"], "added", "1"),
                                  (rows[-1]["payload"]["effect"], "credits", [dict(book="B", amount="400")])):
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, field):
                with patch.dict(row, {field: wrong}):
                    audit_capital(rows, funded, commands, installs)

        off = {"mode": "OFF"}
        funded["grant"]["principal_limit"] = rows[0]["payload"]["command"]["principal_limit"] = off
        for item in rows:
            item["payload"]["effect"]["remaining_principal"] = off
        audit_capital(rows, funded, commands, installs)
        with patch.dict(draw, remaining_principal="2200"), self.assertRaisesRegex(AssertionError, "remaining_principal"):
            audit_capital(rows, funded, commands, installs)


if __name__ == "__main__":
    unittest.main()
