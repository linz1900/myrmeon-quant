"""Simultaneously outstanding Spot GTC obligations in three controlled books."""
from decimal import Decimal
from hashlib import sha256
import json
import subprocess
import time
from urllib.parse import parse_qsl

from check_desk_mixed_grants import MixedPeer
from check_desk_settlement import closed_journal
from check_supervised_execution import EXE, read, stop_test_supervisor, write_feed
from check_supervised_retirement import wait_for
from spot_archive_custody import retain_desk


# Successive owners each see only one of B's fills, in opposite halves.
# Only a later complete response can support settlement.
class ParallelPeer(MixedPeer):
    equal_bid = False
    outside = False
    extra = None
    gaps = {3: {"B": 34}, 4: {"B": 33}}
    settled = {"A": 3, "B": 5}
    omit = ()

    def match(self, clients):
        with self.lock:
            now = time.time_ns() // 1_000_000
            for name, quantities, state, trade_id in (("A", ["0.02"], "CANCELED", 22),
                                                      ("B", ["0.02", "0.03"], "FILLED", 33)):
                row, fills = self.orders[clients[name]]
                assert row["status"] == "NEW" and row["origQty"] == "0.05" and not fills
                row.update(status=state, executedQty=str(sum(map(Decimal, quantities))), transactTime=now)
                for offset, quantity in enumerate(quantities):
                    fills.append(dict(orderId=row["orderId"], id=trade_id + offset, time=now, symbol=row["symbol"],
                                      qty=quantity, price=row["price"], commission="0.00000001",
                                      commissionAsset="USDT", isBuyer=True, side="BUY", positionSide="BOTH"))

    def route(self, method, path, params):
        status, result = super().route(method, path, params)
        if method == "GET" and path == "/api/v3/myTrades":
            result = [t for t in result if t["id"] not in self.omit]
        if method == "GET" and path in {"/api/v3/order", "/api/v3/openOrders"}:
            for row in result if isinstance(result, list) else [result]:
                row.update(orderListId=-1, updateTime=row.pop("transactTime"))
        return status, result


class DualGapPeer(ParallelPeer):
    # First lose both histories, then supply a complete B while A remains unknown.
    gaps = {3: {"A": 22, "B": 34}, 4: {"A": 22, "B": 33}, 5: {"A": 22}}
    settled = {"A": 6, "B": 5}


class EqualBidPeer(DualGapPeer):
    equal_bid = True


class ReceiptPeer(EqualBidPeer):
    """Only the original placement reply carries the full ACK evidence."""
    missing_late_ack = False

    def start_depth(self, lane, reader):
        from contextlib import ExitStack
        from spot_receipt_depth import receipt_depth
        self.depth = ExitStack()
        return self.depth.enter_context(receipt_depth(lane, reader))

    def close(self):
        try:
            if hasattr(self, "depth"):
                self.depth.close()
        finally:
            super().close()

    def route(self, method, path, params):
        status, result = super().route(method, path, params)
        if method == "POST" and path == "/api/v3/order" and status == 200:
            # The peer owns transactTime and orderId. Do not change the GET rows.
            result = dict(result, orderListId=-1, cummulativeQuoteQty="0")
        return status, result


class _LostReceiptPeer(ReceiptPeer):
    def __init__(self, *args, **kwargs):
        from threading import Event
        self.blocked, self.released, self.finished = Event(), Event(), Event()
        self.timed_out = False
        super().__init__(*args, **kwargs)

    def handle(self, handler):
        if handler.command != "POST":
            return super().handle(handler)
        respond = handler.send_response
        def before_headers(code, *args, **kwargs):
            if code == 200 and len(self.orders) == self.block_at:
                self.blocked.set()
                if not self.released.wait(20):
                    self.timed_out = True
                # The original Service has exited. This request receives
                # no HTTP response and must never be submitted again.
                raise ConnectionAbortedError("controlled loss before placement reply")
            return respond(code, *args, **kwargs)
        handler.send_response = before_headers
        try:
            super().handle(handler)
        except ConnectionAbortedError:
            if not self.blocked.is_set():
                raise
            self.finished.set()
        finally:
            handler.send_response = respond


class LostReceiptPeer(_LostReceiptPeer):
    block_at = 3


class LostManualReceiptPeer(_LostReceiptPeer):
    block_at = 4
    missing_late_ack = True


class JointSettlementPeer(EqualBidPeer):
    # No partial history can release either book. Both terminal orders
    # first become provable under the same replacement writer.
    gaps = {3: {"A": 22, "B": 34}, 4: {"A": 22, "B": 33}}
    settled = {"A": 5, "B": 5}


class ConflictingTradePeer(JointSettlementPeer):
    # Both native orders claim trade 22. B also lacks its second fill on
    # the first pass. Keep true venue balances and stored fills independent.
    gaps = {3: {"A": None, "B": 34}, 4: {"A": None, "B": None}}
    collision = False

    def route(self, method, path, params):
        status, result = super().route(method, path, params)
        if self.collision and method == "GET" and path == "/api/v3/myTrades":
            result = [dict(t, id=22) if t["id"] == 33 else t for t in result]
        return status, result


class OutsidePeer(EqualBidPeer):
    """Fourth native bid aliases A's client ID. Never add it to submitted orders."""
    outside = True
    gaps = {}
    settled = {}
    observed = None
    unpriced = False

    def sample(self, clients, epoch):
        with self.lock:
            source, _ = self.orders[clients["A"]]
            self.observed = time.time_ns() // 1_000_000
            self.unpriced = epoch == 2
            self.taker_bps = 20 if epoch == 5 else 10
            if epoch == 2:
                self.extra = dict(source, orderId=9904, orderListId=-1, updateTime=self.observed)
                del self.extra["transactTime"]
            elif epoch == 4:
                self.extra = None

    def holdings(self):
        rows = super().holdings()
        if self.extra:
            quote = rows[0]
            assert quote["asset"] == "USDT"
            quote.update(free=str(Decimal(quote["free"]) - Decimal("5.25")),
                         locked=str(Decimal(quote["locked"]) + Decimal("5.25")))
        return rows

    def route(self, method, path, params):
        status, result = super().route(method, path, params)
        if self.observed and method == "GET":
            if path == "/api/v3/account":
                result.update(updateTime=self.observed, openOrdersComplete=True,
                              nextCursor=None, openOrderCount=3 + int(bool(self.extra)))
                if not self.unpriced:
                    result.update(makerCommission=10, takerCommission=self.taker_bps)
            if path == "/api/v3/openOrders" and self.extra:
                result.insert(0, dict(self.extra))
        return status, result


def audit_economics(view, report, funded, commands, pages, epoch, peer):
    cap = view["capital"]
    source = cap["source_balance"]
    assert view["status"] == "OK" and cap["projection"] == "DURABLE"
    for key in ("grant", "allocated_principal", "remaining_principal", "task_remaining", "task_committed"):
        assert cap[key] == funded[key], key
    assert (source["book"], source["asset"], source["settlement_due"]) == ("desk-tickets", "USDT", "0")
    assert (source["free"], source["reserved"]) == (
        ("8794.74475", "5.25525") if peer.equal_bid else ("8789.8899", "10.1101"))
    contracts = {name: dict(commands[name]["contract"], grant_id=funded["grant"]["grant_id"],
                            grant_generation=funded["grant"]["grant_generation"]) for name in pages}
    assert len(cap["contracts"]) == len(pages)
    assert {c["strategy_id"]: c for c in cap["contracts"]} == contracts
    books = {b["strategy_id"]: b for b in cap["allocations"]}
    assert len(cap["allocations"]) == 2 and books.keys() == commands.keys()
    inventory = view["inventory"]
    assert inventory["instrument"] == "BTCUSDT" and inventory["asset"] == "BTC"
    assert inventory["financial_revision"] == source["financial_revision"]
    quantities = {"desk-tickets": "0"}
    reserved = Decimal(source["reserved"])
    wallet = Decimal("8800")
    for name, principal, filled, fees in (
            ("A", "800", "0.02", "0.00000001"), ("B", "400", "0.05", "0.00000002")):
        book = books[name]
        assert book["strategy_id"] == name and book["task_id"] == "trend" and book["allocation_id"] == name.lower()
        assert book["principal"] == book["managed_principal"] == book["principal_sources"]["initial"] == principal
        _expect(f"epoch {epoch} {name} principal sources", book["principal_sources"],
                dict(initial=principal, added="0", split_in="0", split_out="0"))
        assert book["financial_revision"] == source["financial_revision"]
        settled = name in peer.settled and epoch >= peer.settled[name]
        quantities[name] = filled if settled else "0"
        cost = Decimal(quantities[name]) * 105
        fee = Decimal(fees if settled else "0")
        hold = Decimal("5.25525") if name in pages and not settled else Decimal(0)
        assert Decimal(book["deployed_capital"]) == cost + hold
        assert Decimal(book["free_cash"]) == Decimal(principal) - cost - fee - hold
        reserved += hold
        wallet += Decimal(book["free_cash"]) + hold
        if name not in pages:
            continue
        page = pages[name]
        assert page["strategy"] == name and page["qty"] == "0.05" and page["price"] == "105"
        assert page["native_order"] == dict(order_type="LIMIT", time_in_force="GTC")
        assert page["writer_started"] and page["handed_off"] and not page["omitted_events"]
        assert page["filled_qty"] == quantities[name] and Decimal(page["fees"]) == fee
        assert Decimal(page["reserved_cash"]) == hold and page["reserved_qty"] == "0"
        assert page["liability"] == ("NONE" if settled else "RESERVED")
        terminal = "CANCELED" if name == "A" else "FILLED"
        # A cross-order dispute quarantines both clients before posting any
        # report, including a transition from ACKED to UNKNOWN.
        gap = epoch in peer.gaps and not isinstance(peer, ConflictingTradePeer)
        _expect(f"{name} state {epoch}", page["state"], terminal if settled else "UNKNOWN" if gap else "ACKED")
        assert Decimal(page["released"]) == (Decimal("5.25525") - cost - fee if settled else 0)
    assert inventory["free_by_strategy"] == quantities
    assert report["responsibilities"]["reserved"] == [dict(amount=format(reserved.normalize(), "f"), asset="USDT")]
    with peer.lock:
        cash, btc = peer.holdings()
        bids = (len(pages) if epoch < 3 or peer.outside else 0) + int(bool(peer.extra))
        locked = Decimal("5.25" if peer.equal_bid else "10.1") + Decimal("5.25") * bids
        assert Decimal(cash["locked"]) == locked and btc["locked"] == "0"
        # A missing trade leaves the entire order unposted, including fees.
        gaps = peer.gaps.get(epoch, {})
        missing = sum(Decimal("2.10000001" if name == "A" else "5.25000002") for name in gaps)
        assert Decimal(cash["free"]) + locked == wallet - missing
        assert Decimal(btc["free"]) == sum(map(Decimal, quantities.values())) + sum(
            Decimal("0.02" if name == "A" else "0.05") for name in gaps)
    print("BOOKS", epoch, [(n, b["free_cash"], b["deployed_capital"]) for n, b in books.items()],
          "BTC", quantities, "held", reserved, "venue", cash, flush=True)


def signed_fields(entry):
    # The synthetic peer strips the signature, then stores parameters in a dict.
    # Inspect its signed payload as well so repeated or blank keys cannot vanish.
    fields = parse_qsl(entry["raw_request_line"].split("?", 1)[1], keep_blank_values=True, strict_parsing=True)
    params = entry["params"]
    assert len(fields) == len(params) and dict(fields) == params
    assert {"timestamp", "recvWindow"} <= params.keys()
    return params.keys() - {"timestamp", "recvWindow"}


def assert_post(entry, client, price, qty):
    assert entry["raw_request_line"].split("?")[0].split()[:2] == ["POST", "/api/v3/order"]
    expected = dict(symbol="BTCUSDT", type="LIMIT", timeInForce="GTC", side="BUY", quantity=qty,
                    price=price, newClientOrderId=client, newOrderRespType="FULL")
    params = entry["params"]
    assert expected.items() <= params.items()
    assert params.keys() - {"timestamp", "recvWindow"} == expected.keys()


def assert_trade_query(params, expected):
    assert params.keys() - {"timestamp", "recvWindow"} == {"symbol", "orderId", "fromId", "limit"}
    assert params.get("symbol") == "BTCUSDT" and params.get("orderId") in expected
    assert params.get("fromId") == "0" and params.get("limit") == "1000"


def audit_reads(peer, start, targets, manual, epoch):
    with peer.lock:
        tape = list(peer.tape)
        assert all(e["authenticated"] and e["tls"] and e["response_status"] == 200 for e in tape)
        for entry in tape:
            signed_fields(entry)
        writes = [e for e in tape if e["method"] != "GET"]
        assert [e["method"] for e in writes] == ["POST"] * 3
        assert [e["params"]["newClientOrderId"] for e in writes] == list(peer.orders)
        for entry, client in zip(writes, peer.orders, strict=True):
            distinct = client == manual and not peer.equal_bid
            assert_post(entry, client, "101" if distinct else "105", "0.1" if distinct else "0.05")
        if peer.equal_bid:
            assert len({native["orderId"] for native, _ in peer.orders.values()}) == 3
            assert all((r["side"], r["type"], r["timeInForce"], r["price"], r["origQty"]) ==
                       ("BUY", "LIMIT", "GTC", "105", "0.05") for r, _ in peer.orders.values())
        assert len(peer.orders) == 3 and set(peer.orders) == peer.submitted
        assert all(e["method"] == "GET" for e in tape[start:])

        def reads(path):
            return [e for e in tape[start:] if e["raw_request_line"].startswith("GET /api/v3/" + path + "?")]

        assert reads("account") and all(e["response"]["balances"] == peer.holdings() for e in reads("account"))
        assert reads("openOrders")
        local = targets if epoch == 2 or peer.outside else {manual}
        native_ids = {peer.orders[client][0]["orderId"] for client in local}
        if peer.extra:
            assert 9904 not in native_ids
            native_ids.add(9904)
        for entry in reads("openOrders"):
            assert not signed_fields(entry), signed_fields(entry)
            assert sorted(row["orderId"] for row in entry["response"]) == sorted(native_ids)
            for row in entry["response"]:
                if peer.extra and row["orderId"] == 9904:
                    _expect("outside order", row, peer.extra)
                    continue
                original, _ = peer.orders[row["clientOrderId"]]
                expected = dict(original)
                expected.update(orderListId=-1, updateTime=expected.pop("transactTime"))
                _expect("open order", row, expected)
        assert {e["response"]["clientOrderId"] for e in reads("order")} == targets
        for entry in reads("order"):
            row = entry["response"]
            original, _ = peer.orders[row["clientOrderId"]]
            params = entry["params"]
            assert params["symbol"] == "BTCUSDT" and signed_fields(entry) in (
                {"symbol", "orderId"}, {"symbol", "origClientOrderId"})
            if "orderId" in params:
                assert params["orderId"] == str(row["orderId"])
            if "origClientOrderId" in params:
                assert params["origClientOrderId"] == row["clientOrderId"]
            assert all(row[k] == original[k] for k in ("orderId", "status", "executedQty", "origQty", "price", "side"))
        expected = {str(peer.orders[key][0]["orderId"]): [t for t in peer.orders[key][1]
                    if t["id"] not in peer.gaps.get(epoch, {}).values()] for key in targets}
        if isinstance(peer, ConflictingTradePeer) and epoch in (3, 4):
            a, b = [str(row["orderId"]) for row, _ in list(peer.orders.values())[1:]]
            assert a != b and [t["id"] for t in expected[a]] == [22]
            assert [t["id"] for t in expected[b]] == ([33] if epoch == 3 else [33, 34])
            expected[b][0] = dict(expected[b][0], id=22)
        assert {e["params"]["orderId"] for e in reads("myTrades")} == set(expected)
        for entry in reads("myTrades"):
            assert_trade_query(entry["params"], expected)
            assert entry["response"] == expected[entry["params"]["orderId"]]
        return {key: [str(t["id"]) for t in expected[str(peer.orders[key][0]["orderId"])]] for key in targets}


def _digest(value):
    return sha256(json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False,
                             separators=(",", ":")).encode()).hexdigest()


def _expect(label, actual, expected):
    if actual != expected or type(actual) is not type(expected):
        if isinstance(expected, dict) and isinstance(actual, dict):
            _expect(label + " fields", sorted(actual), sorted(expected))
            for key, value in expected.items():
                _expect(f"{label}.{key}", actual[key], value)
        def summary(value):
            text = repr(value)
            return text if len(text) <= 140 else text[:110] + "... " + _digest(value)[:12]
        raise AssertionError(f"{label}: expected {summary(expected)}, got {summary(actual)}")


def _fields(label, row, **fields):
    for key, value in fields.items():
        if key not in row:
            raise AssertionError(f"{label}: missing {key}")
        _expect(f"{label}.{key}", row[key], value)


def audit_recovery(proof, peer, observed, clients, epoch, collection=()):
    """Bind the signed lookup results to individual recovery diagnostics."""
    label = f"epoch {epoch} recovery"
    gaps = {clients[name] for name in peer.gaps.get(epoch, {})}
    collision = isinstance(peer, ConflictingTradePeer) and epoch in (3, 4)
    state = "CONFLICT" if collision else "UNKNOWN"
    issue = ("Binance order or trade identity claimed by multiple orders" if collision
             else "Binance order or fill history unverified")
    for field in ("expected_order_ids", "observed_order_ids"):
        _expect(label + " " + field, sorted(proof[field]), sorted(observed))
    _fields(label, proof, expected_order_count=len(observed), order_count=len(observed))
    _expect(label + " clients", sorted(row["client_order_id"] for row in proof["orders"]), sorted(observed))
    issues = [f"LIABILITY_ORDER: {client}: {state}: {issue}" for client in gaps]
    if collision:
        issues.extend(f"LIABILITY_ORDER: {client}: conflicting clients for native order or trade id"
                      for client in gaps)
    _expect(label + " issues", sorted(proof["issues"]), sorted(issues + list(collection)))
    for row in proof["orders"]:
        client = row["client_order_id"]
        native, _ = peer.orders[client]
        status = state if client in gaps else "OPEN" if native["status"] == "NEW" else "TERMINAL"
        _fields(f"{label} {client}", row, status=status, venue_order_id=str(native["orderId"]),
                native_trade_ids=observed[client], issue=issue if client in gaps else None)


def audit_capital(rows, funded, commands, installs):
    """Only the two draws move principal, before the manual reservation."""
    capital = [e for e in rows if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"]
    grant = funded["grant"]
    _fields("opening grant", grant, grant_id="desk-test", grant_generation=1, revoked=False)
    off = {"mode": "OFF"}
    if grant["principal_limit"] != off:
        _fields("opening grant", grant, principal_limit="3000")
    opening = dict(grant, action="AUTHORIZE", command_id="first-grant")
    del opening["revoked"]
    amounts = {"A": "800", "B": "400"}
    draws = [dict(action="ALLOCATE", command_id="draw-" + name.lower(), allocation_id=name.lower(),
                  task_id="trend", strategy_id=name, amount=amount, allow_additional_principal=True,
                  grant_id=grant["grant_id"], grant_generation=grant["grant_generation"])
             for name, amount in amounts.items()]
    expected = [opening, *draws, commands["A"], commands["B"]]
    _expect("capital commands", [e["payload"]["command"]["action"] for e in capital],
            [cmd["action"] for cmd in expected])
    positions = [e["sequence"] for e in (capital[0], capital[1], capital[2], installs[0],
                                         capital[3], installs[1], capital[4], installs[2])]
    _expect("capital and order sequence", positions, sorted(set(positions)))
    for i, (event, cmd) in enumerate(zip(capital, expected, strict=True)):
        label = f"capital seq={event['sequence']} {cmd['command_id']}"
        body = event["payload"]
        _fields(label, event, stream_epoch=1)
        _fields(label, body, command=cmd, account=grant["principal_source"]["account"],
                venue="binance", product="SPOT", settlement_asset="USDT")
        effect = body["effect"]
        name = (None, "A", "B", "A", "B")[i]
        draw = i in (1, 2)
        credits = [dict(book=name, amount=amounts[name])] if draw else []
        _fields(label, effect, source_book="desk-tickets", credits=credits,
                remaining_principal=off if grant["principal_limit"] == off else ("3000", "2200", "1800", "1800", "1800")[i],
                net_inflow_by_strategy={name: amounts[name]} if name else {})
        if draw:
            total = "800" if i == 1 else "1200"
            _fields(label, effect, task_id="trend", task_committed=total, committed_principal=total,
                    desk_free_after_ack="9200" if i == 1 else "8800")
        elif "desk_free_after_ack" in effect or "committed_principal" in effect:
            raise AssertionError(f"{label}: unexpected cash movement or principal charge")
        affected = effect["affected_allocations"]
        _expect(label + " affected allocations", len(affected), int(name is not None))
        if name:
            _fields(label, affected[0], strategy_id=name, task_id="trend", allocation_id=name.lower(),
                    principal=amounts[name], principal_sources=dict(initial=amounts[name], added="0",
                                                                  split_in="0", split_out="0"))
        if i >= 3:
            _fields(label, effect, contract_id=cmd["contract"]["contract_id"],
                    contract_generation=cmd["contract"]["generation"])


def audit_attempt(placed, related, page=None):
    order, body = placed["order_ref"], placed["payload"]
    owner = placed["strategy_instance"]
    if owner is None:
        # A personal installation has no strategy. Its transport uses the book.
        _fields("personal installation", body, personal_book="desk-tickets")
        owner = body["personal_book"]
    label = f"{owner} seq={placed['sequence']} attempt"
    generation = placed["auth_generation"]
    attempt = _digest(dict(schema="myrmeon-send-attempt/1", order=order, auth_generation=generation,
                           writer_attempt=0))
    _fields(label, body, order_id=order, auth_generation=generation)
    if page is not None:
        _fields(label, page, attempt_id=attempt, id=order, client_order_id=body["client_order_id"])
    facts = [e for e in related if e["type"] == "TRANSPORT_INSTALLED"]
    _expect(label + " writer facts", len(facts), 2)
    for event, kind in zip(facts, ("WRITER_STARTED", "HANDED_OFF"), strict=True):
        _fields(label, event, stream_epoch=1, attempt_ref=attempt, strategy_instance=owner,
                auth_generation=generation, order_ref=order)
        _fields(label, event["payload"], kind=kind, logical_order_id=order, attempt_id=attempt)
    start, handoff = facts
    first = next((e for e in related if e["type"] == "ORDER_ACKNOWLEDGED"), None)
    if not first or not placed["sequence"] < start["sequence"] < handoff["sequence"] < first["sequence"]:
        raise AssertionError(f"{label}: expected install, writer start, handoff, ACK in order")
    for event in related:
        if event["type"] in ("ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL"):
            _fields(f"{label} seq={event['sequence']}", event, attempt_ref=attempt)


def audit_receipt(prior, placed, name):
    label = f"{name} receipt seq={prior['sequence']}"
    data, order = prior["payload"], placed["order_ref"]
    proposal, receipt = data["original_proposal"], data["receipt"]
    key = _digest(proposal["decision_key"])
    generation = placed["auth_generation"]
    _fields(label, prior, type="DECISION_ACCEPTED", strategy_instance=name, stream_epoch=1,
            sequence=placed["sequence"] - 1, auth_generation=generation)
    _fields(label, proposal, strategy_instance=name, auth_generation=generation)
    _fields(label, proposal["decision_key"], strategy_id=name)
    derived = _digest(dict(schema="myrmeon-order/1", decision=key, action_index=0,
                           venue="binance", instrument="BTCUSDT", side="BUY"))
    _expect(label + " logical order", order, derived)
    _fields(label, data, orders=[order], decision_key=key, payload_digest=proposal["payload_digest"])
    _fields(label, receipt, decision_key=key, accepted_cursor=placed["sequence"])
    _fields(label, receipt["disposition"], disposition="ACCEPTED")
    _expect(label + " refs", len(receipt["order_refs"]), 1)
    body = placed["payload"]
    _fields(label, body, strategy=name, decision_key=key, side="BUY", qty="0.05", price="105",
            instrument="BTCUSDT", product="SPOT", venue="binance", native_order=dict(order_type="LIMIT", time_in_force="GTC"))
    _fields(label, receipt["order_refs"][0], logical_order_id=order, strategy_instance=name,
            domain=placed["domain_id"], economic_revision=receipt["economic_revision"],
            logical_payload_digest=data["payload_digest"], mode="LIVE_CONTROLLED", auth_generation=generation,
            **{k: body[k] for k in ("client_order_id", "side", "qty", "price", "venue", "instrument",
                                     "product", "native_order", "reserved_cash", "reserved_qty")})


def audit_journal(rows, commands, pages, peer, ticket, epoch, funded, account):
    installs = [e for e in rows if e["type"] == "ORDER_INSTALLED"]
    assert len(installs) == 3 and installs[0]["order_ref"] == ticket["id"]
    assert installs[0]["payload"]["personal_book"] == "desk-tickets"
    assert installs[0]["payload"]["client_order_id"] == ticket["client_order_id"]
    manual = [e for e in rows if e["order_ref"] == ticket["id"]]
    ack, = [e for e in manual if e["type"] == "ORDER_ACKNOWLEDGED"]
    assert ack["payload"]["state"] == "ACKED" and ack["strategy_instance"] == "desk-tickets"
    assert installs[0]["sequence"] < ack["sequence"] < installs[1]["sequence"]
    assert not any(e["type"] in {"FILL_APPLIED", "ORDER_TERMINAL"} for e in manual)
    audit_capital(rows, funded, commands, installs)
    _expect("total writer facts", sum(e["type"] == "TRANSPORT_INSTALLED" for e in rows), 6)
    for placed in installs:
        related = [e for e in rows if e["order_ref"] == placed["order_ref"]]
        audit_attempt(placed, related, pages.get(placed["strategy_instance"]))
    keys = [e["payload"]["decision_key"] for e in installs[1:]]
    assert all(keys) and len(set(keys)) == 2
    assert [e["order_ref"] for e in installs[1:]] == [pages[name]["id"] for name in commands]
    assert sum(e["type"] == "FILL_APPLIED" for e in rows) == sum(
        n for name, n in (("A", 1), ("B", 2)) if name in peer.settled and epoch >= peer.settled[name])
    assert sum(e["type"] == "ORDER_TERMINAL" for e in rows) == sum(epoch >= at for at in peer.settled.values())
    for event, (name, page) in zip(installs[1:], pages.items(), strict=True):
        prior = rows[event["sequence"] - 2]
        audit_receipt(prior, event, name)
        _fields(name, event, strategy_instance=name, stream_epoch=1)
        client = event["payload"]["client_order_id"]
        assert client == page["client_order_id"]
        native, trades = peer.orders[client]
        assert str(native["orderId"]) == page["venue_order_id"] and native["side"] == "BUY"
        assert native["timeInForce"] == "GTC" and native["price"] == "105" and native["origQty"] == "0.05"
        local = [e for e in rows if e["order_ref"] == page["id"]]
        acks = [e["payload"]["state"] for e in local if e["type"] == "ORDER_ACKNOWLEDGED"]
        missing = name in peer.gaps.get(3, {}) and epoch >= 3 and not isinstance(peer, ConflictingTradePeer)
        _expect(f"{name} acknowledgement history", acks, ["ACKED", "UNKNOWN"] if missing else ["ACKED"])
        assert all(e["strategy_instance"] == name for e in local if e["type"] != "RECOVERY_OBSERVED")
        settled = peer.settled.get(name)
        fills = [e for e in local if e["type"] == "FILL_APPLIED"]
        terminals = [e for e in local if e["type"] == "ORDER_TERMINAL"]
        if settled is None or epoch < settled:
            assert not fills and not terminals
            continue
        terminal, = terminals
        assert terminal["stream_epoch"] == settled and terminal["strategy_instance"] == name
        assert terminal["payload"]["state"] == page["state"] == native["status"]
        assert terminal["payload"]["filled_qty"] == page["filled_qty"]
        for fill, trade in zip(fills, trades, strict=True):
            assert fill["sequence"] < terminal["sequence"] and fill["stream_epoch"] == settled
            assert fill["strategy_instance"] == name
            report = fill["payload"]["report"]
            assert report["provenance"] == "recovery-observed" and report["client_order_id"] == client
            assert report["venue_order_id"] == str(trade["orderId"]) == page["venue_order_id"]
            assert report["native_trade_id"] == str(trade["id"]) and report["qty"] == trade["qty"]
            _fields("native fill scope", report, venue="binance", account=account, instrument="BTCUSDT")
            identity = dict(schema="myrmeon-native-fill/1", venue="binance", account=account,
                            instrument="BTCUSDT", native_trade_id=str(trade["id"]))
            _expect(f"{name} fill identity", fill["fill_ref"], _digest(identity))
            assert report["time"]["ticks_ns"] == trade["time"] * 1_000_000 and report["price"] == "105"
            assert report["fee_asset"] == "USDT" and report["fee"] == trade["commission"] == "0.00000001"
            settlement = fill["payload"]["settlement"]
            assert settlement["fee"] == report["fee"] and Decimal(settlement["cost_basis"]) == Decimal(trade["qty"]) * 105


def exercise_parallel(out, peer, proc, control, bins, db, svc, call, status, funded, ticket,
                      commands, sizes, activate, journal, order):
    assert sizes == {"A": "0.05", "B": "0.05"}
    manual = ticket["client_order_id"]
    pages, pids = {}, {}

    def inspect(epoch, active):
        report = control("--config", str(out / "control.json"), "--action", "status")
        view = wait_for(lambda: call(dict(action="STATUS", inventory_instrument="BTCUSDT")),
                        lambda r: r["capital"]["projection"] == "DURABLE")
        workers = view["workers"]
        if epoch == 1:
            current = {w["strategy_id"]: w["worker_pid"] for w in workers if w["worker_ready"] and not w["error"]}
            assert len(set(current.values())) == len(active) == len(workers) and all(current.values())
            assert set(current) == set(active) and pids.items() <= current.items()
            pids.update(current)
        else:
            assert not workers and not view["capital"]["source_balance"]["funding_evidence_ready"]
            assert report["stopped"] and report["send_control"] == "AWAITING_SEND_GRANT"
            assert report["gateway_stopped"] and report["gateway_sent"] == 0
            assert report["economic_restore_complete"] == (epoch not in peer.gaps and not peer.outside)
        for name in active:
            contract = commands[name]["contract"]["contract_id"]
            page, = control("history-live", str(out), "orders", "0", "25", contract)["data"]
            if name in pages:
                for key in ("id", "client_order_id", "venue_order_id", "attempt_id"):
                    assert pages[name][key] == page[key]
                if name in peer.settled and epoch > peer.settled[name]:
                    assert pages[name] == page
            pages[name] = page
        audit_economics(view, report, funded, commands, pages, epoch, peer)
        personal = order("STATUS")
        if epoch in peer.gaps or (peer.outside and epoch >= 2):
            assert not personal.get("orders") and personal["status"] == "REJECTED", personal
            assert personal["reason"] == "unsupported: PERSONAL_REQUEST_INVALID", personal
            if isinstance(peer, JointSettlementPeer):
                # Use the actual prior manual ticket, not an invalid ID. In
                # these two cases reconciliation blocks even a scoped cancel.
                reply = order("CANCEL", order=ticket["id"], order_revision=ticket["revision"])
                _fields("blocked manual cancellation", reply, status="REJECTED",
                        reason="unsupported: PERSONAL_REQUEST_INVALID")
                after = control("--config", str(out / "control.json"), "--action", "status")
                assert after["gateway_stopped"] and after["gateway_sent"] == 0
                assert after["stopped"] and after["send_control"] == "AWAITING_SEND_GRANT"
                assert not after["economic_restore_complete"] and not peer.cancelled.is_set()
                print("PASS manual cancellation refused during disputed recovery", epoch, flush=True)
            # A refused, unpriced observation blocks reconciliation without
            # installing an external obligation in the ledger.
            assert report["unresolved_settlement"] is (not (peer.outside and epoch == 2))
            print("PASS withheld personal status during reconciliation", personal["status"], personal.get("reason"), flush=True)
            return
        current_ticket, = personal["orders"]
        if isinstance(peer, JointSettlementPeer):
            _expect("manual revision", current_ticket["revision"], ticket["revision"])
            assert current_ticket["cancelable"] is (epoch == 1)
            assert ("CANCEL" in personal["actions"]) is (epoch == 1)
        assert personal["state"] == "ACKED" and personal["funds_reserved"] and current_ticket["id"] == ticket["id"]
        assert current_ticket["client_order_id"] == manual and not current_ticket["fills"]
        assert current_ticket["venue_order_id"] == ticket["venue_order_id"] == str(peer.orders[manual][0]["orderId"])
        principal, fee = ("5.25", "0.00525") if peer.equal_bid else ("10.1", "0.0101")
        # A quote-asset fee buffer is part of the cash hold. reserved_fee
        # represents a separate fee-asset reservation.
        native = peer.orders[manual][0]
        assert Decimal(native["price"]) * Decimal(native["origQty"]) == Decimal(principal)
        for t in (ticket, current_ticket):
            _fields("personal reservation", t, reserved_cash=str(Decimal(principal) + Decimal(fee)),
                    reserved_fee="0", reserved_qty="0")
            assert Decimal(t["reserved_cash"]) - Decimal(principal) == Decimal(principal) / 1000

    for name, command in commands.items():
        wait_for(status, lambda r: r["capital"]["source_balance"]["funding_evidence_ready"])
        activate(command)
        if name == "B" and isinstance(peer, LostReceiptPeer):
            from check_desk_receipts import interrupted_prefix
            return interrupted_prefix(svc, peer, proc, db)
        wait_for(journal, lambda rows: any(e["type"] == "ORDER_ACKNOWLEDGED" and e["strategy_instance"] == name
                                          for e in rows))
        inspect(1, [*pages, name])
        if name == "A" and isinstance(peer, ReceiptPeer):
            # Retain the exact opening and two receipt files before B is
            # activated. The first replacement never receives B's record.
            from pathlib import Path
            folder = Path(svc["status_file"]).with_suffix(".placements")
            peer.early_records = {p.stem: p.read_bytes() for p in folder.glob("*.json")}
            assert set(peer.early_records) == {"opening", ticket["id"], pages["A"]["id"]}, list(peer.early_records)
            from check_desk_receipts import capital_links, live_prefix
            original = live_prefix(db, "domain:" + svc["domain"]["domain_id"])
            peer.early_capital = capital_links(folder, original, 4)
            peer.early_witness = retain_desk(peer.custody_dir / "before-b.json", db,
                                             "domain:" + svc["domain"]["domain_id"],
                                             peer.early_records, peer.early_capital)
            assert proc.poll() is None
    clients = {name: page["client_order_id"] for name, page in pages.items()}
    assert [manual, *clients.values()] == list(peer.orders)
    print("PASS simultaneous GTC", pids, "distinct clients", clients, flush=True)
    stream = "domain:" + svc["domain"]["domain_id"]
    ready = out / "service-ready.json"
    writers = {read(ready)["writer_instance_id"]}
    if isinstance(peer, ReceiptPeer):
        from check_desk_receipts import audit_receipts, live_prefix
        assert proc.poll() is None
        snapshot = audit_receipts(svc, peer, live_prefix(db, stream), commands, pages, ticket, funded)
        peer.final_witness = retain_desk(peer.custody_dir / "complete.json", db, stream, snapshot, peer.final_capital)
        assert proc.poll() is None
        if hasattr(peer, "late_plan"):
            from spot_receipt_principal import allocate_after_placement
            manual = None
            if peer.late_manual:
                from functools import partial
                from spot_receipt_manual import place_after_allocation
                manual = partial(place_after_allocation, out, control, peer, svc, status, db, stream,
                                 commands, pages, ticket, funded, proc=proc)
            return allocate_after_placement(peer, db, stream, call, status, svc, snapshot, proc, manual=manual)
    stop_test_supervisor(proc)
    prefix, marks = closed_journal(db, stream)
    assert [m[0] for m in marks] == [1]
    account = svc["domain"]["account"]
    audit_journal(prefix, commands, pages, peer, ticket, 1, funded, account)
    if isinstance(peer, ReceiptPeer):
        assert proc.poll() is not None
        peer.early_witness.compare_closed(prefix, final=False)
        peer.final_witness = peer.final_witness.compare_closed(prefix, final=True)
        peer.early_witness = peer.final_witness.earlier_comparison(peer.early_witness)
        peer.final_records = audit_receipts(svc, peer, prefix, commands, pages, ticket, funded, previous=snapshot)
        assert all(peer.final_records[k] == v for k, v in peer.early_records.items())
        print("PASS parallel-receipts: 3 signed POST ACKs, unchanged opening and 3 placement records, "
              "3 open bids, 15.76575 USDT reserved, no fills before shutdown", flush=True)
        return
    for epoch in range(2, 7 if peer.outside else max(peer.settled.values()) + 2):
        if peer.outside:
            peer.sample(clients, epoch)
        elif epoch == 3:
            peer.match(clients)
        gaps = peer.gaps.get(epoch, {})
        peer.omit = tuple(value for value in gaps.values() if value is not None)
        collision = isinstance(peer, ConflictingTradePeer) and epoch in (3, 4)
        if isinstance(peer, ConflictingTradePeer):
            peer.collision = collision
        start = len(peer.tape)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        with (out / "supervisor.log").open("ab") as log:
            child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                     cwd=out, stdout=log, stderr=log)
        try:
            def current():
                assert child.poll() is None
                return read(ready) if ready.exists() else {}

            boot = wait_for(current, lambda r: r.get("restore_epoch") == epoch, seconds=35)
            assert boot["writer_instance_id"] and boot["writer_instance_id"] not in writers and boot["stopped"]
            writers.add(boot["writer_instance_id"])
            diag = read(out / "service-status.recovery.json")
            proof = diag["liability_recovery"]
            assert diag["current_epoch"] == epoch and diag["durable_prefix"] == len(prefix)
            assert diag["account_authority"] == "NATIVE_READ_ONLY" and proof["native_collector_ran"]
            collection = []
            if peer.outside:
                print("EXTERNAL", epoch, diag["external_order_count"], proof["issues"], flush=True)
                assert diag["external_order_count"] == int(epoch >= 3) and not diag["monitor_quarantine"]
                assert diag["recovery_proof"]["local_order_coverage"] and not diag["can_recheck_personal"]
                collection = ["LIABILITY_COLLECTION: " + (
                    "SPOT_OPEN_SET_MISMATCH" if epoch < 4 else "EXTERNAL_SPOT_OBLIGATION_UNRESOLVED")]
                if peer.unpriced:
                    collection.append("UNRANGED_SPOT_OBSERVATION_REFUSED")
            assert proof["complete"] == diag["liability_recovered"] == (epoch not in peer.gaps and not peer.outside)
            counts = (proof["unknown_count"], proof["conflict_count"])
            if collision:
                print("TRADE COLLISION", epoch, counts, proof["issues"], flush=True)
                assert not diag["can_recheck_personal"]
                _expect("quarantined clients", sorted(diag["monitor_quarantine"]), sorted(clients.values()))
            else:
                assert not diag["monitor_quarantine"]
                if not gaps:
                    assert not diag["can_recheck_personal"]
            assert counts == ((0, 2) if collision else (len(gaps), 0)), counts
            assert proof["open_count"] == (3 if epoch == 2 or peer.outside else 1)
            assert proof["terminal_count"] == sum(epoch == at for at in peer.settled.values())
            targets = {manual} | {c for n, c in clients.items() if n not in peer.settled or epoch <= peer.settled[n]}
            if gaps or peer.outside:
                assert not boot["economic_restore_complete"] and boot["restore_reason"] == "VENUE_RECONCILIATION_INCOMPLETE"
            else:
                wait_for(current, lambda r: r["economic_restore_complete"])
            inspect(epoch, commands)
        finally:
            stop_test_supervisor(child)
        closed, updated = closed_journal(db, stream)
        assert updated[:-1] == marks and updated[-1][0] == epoch and closed[:len(prefix)] == prefix
        assert all(e["type"] in {"RECOVERY_OBSERVED", "ORDER_ACKNOWLEDGED", "ORDER_TERMINAL", "FILL_APPLIED"}
                   for e in closed[len(prefix):])
        audit_journal(closed, commands, pages, peer, ticket, epoch, funded, account)
        observed = audit_reads(peer, start, targets, manual, epoch)
        audit_recovery(proof, peer, observed, clients, epoch, collection)
        if peer.outside:
            audit_inventory(closed, clients, peer, epoch, peer.tape[start:])
            if epoch >= 3:
                audit_quarantine(closed, svc["domain"]["account"], clients, epoch)
        print("PASS stopped epoch", epoch, boot["restore_reason"], observed, "writes 0", flush=True)
        prefix, marks = closed, updated
    if peer.outside:
        print("PASS outside bid disappeared, one external liability, no local release, three signed POSTs", flush=True)
    else:
        print("PASS manual held, A partial canceled, B filled once, three signed POSTs, settlement epochs", peer.settled, flush=True)


def audit_inventory(events, clients, peer, epoch, requests):
    cuts = [e for e in events if e["payload"].get("disposition") == "SPOT_INVENTORY_OBSERVED"]
    assert [e["stream_epoch"] for e in cuts] == list(range(3, epoch + 1))
    wallets = [r["response"] for r in requests if r["raw_request_line"].startswith("GET /api/v3/account?")]
    assert len(wallets) >= 2
    if epoch == 2:
        assert all("makerCommission" not in w and "takerCommission" not in w for w in wallets)
        assert all(w["openOrderCount"] == 4 and w["uid"] == 7819 for w in wallets)
        return
    current = cuts[-1]
    _fields("outside observation", current, type="RECOVERY_OBSERVED", strategy_instance=None, order_ref=None)
    data = current["payload"]
    _fields("inventory continuity", data, schema="myrmeon-spot-unranged-inventory/2", range_event_id=None,
            previous_inventory_event=cuts[-2]["event_id"] if epoch > 3 else "0" * 64)
    scan = data["scan"]
    assert all(w == scan["wallet"] for w in wallets)
    assert scan["wallet"] == scan["after"] and scan["wallet"]["balances"] == peer.holdings()
    _fields("outside scope", scan, venue="binance", product="SPOT", native_account_uid=7819)
    _fields("outside wallet", scan["wallet"], uid=7819, accountType="SPOT", updateTime=peer.observed,
            openOrdersComplete=True, openOrderCount=4 if epoch == 3 else 3, nextCursor=None,
            makerCommission=10, takerCommission=20 if epoch == 5 else 10)
    page, = scan["pages"]
    _fields("outside page", page, cursor=None, next_cursor=None, observed_ms=peer.observed)
    expected = []
    if epoch == 3:
        assert peer.extra["clientOrderId"] == clients["A"]
        expected.append(peer.extra)
    for row, _ in peer.orders.values():
        native = dict(row)
        native.update(orderListId=-1, updateTime=native.pop("transactTime"))
        expected.append(native)
    _expect("durable signed inventory", page["orders"], expected)


def audit_quarantine(events, account, clients, epoch):
    """Reconstruct the one unowned native debit and three distinct allocations."""
    cuts = [e["payload"] for e in events if e["payload"].get("disposition") == "SPOT_INVENTORY_OBSERVED"]
    source = "BINANCE_SPOT_ACCOUNT_OPEN_ORDERS"
    scope = dict(account=account, native_account_uid=7819, product="SPOT", venue="binance")
    seen = cuts[0]["scan"]
    current = cuts[-1]
    extra, *known = seen["pages"][0]["orders"]
    assert extra["orderId"] == 9904 and extra["clientOrderId"] == clients["A"]

    def key(row):
        return dict(scope, instrument="BTCUSDT", native_id_type="ORDER_ID", native_id=str(row["orderId"]))

    local = {}
    installs = [e for e in events if e["type"] == "ORDER_INSTALLED"]
    terms = dict(side="BUY", price="105", original_qty="0.05", cumulative_qty="0")
    for row, placed, name in zip(known, installs, ("desk-tickets", "A", "B"), strict=True):
        native = key(row)
        assert row["clientOrderId"] == placed["payload"]["client_order_id"]
        assert row["orderId"] != 9904
        local[_digest(native)] = dict(terms, native_key=native, logical_order_id=placed["order_ref"],
                                      strategy=name, client_order_id=row["clientOrderId"], local_state="ACKED",
                                      reserved_asset="USDT", reserved_debit="5.25525")
    assert len(local) == 3 and _digest(key(extra)) not in local
    external = dict(terms, native_key=key(extra), attribution="EXTERNAL", execution_state="OPEN",
                    native_status="NEW", current_client_id=clients["A"], original_client_id=None,
                    missing=["execution_owner", "original_client_id"], source=source,
                    observed_at_ms=seen["wallet"]["updateTime"], order_updated_at_ms=extra["updateTime"],
                    remaining_qty="0.05", asset="USDT", principal="5.25", fee_upper_bps=10,
                    fee_hold="0.00525", required_hold="5.25525", raw=extra)
    gone = epoch >= 4
    locked = "15.75" if gone else "21"
    resources = dict(total="10000", venue_free="9984.25" if gone else "9979", venue_locked=locked,
                     local_reserved="15.76575", local_required="15.76575", external_principal="5.25",
                     external_fee="0.00525", external_required="5.25525", lock_overlap=locked,
                     # Unranged inventory cannot certify any usable amount.
                     additional_hold="5.271" if gone else "0.021", effective_hold="21.021", usable=None)
    restrictions = ["UNRANGED_QUARANTINE"]
    # At 20 bps all three local bids require 5.2605 each. A cheaper
    # observation can reprice them but cannot clear the missing bid's peak.
    if epoch >= 5:
        resources.update(external_fee="0.0105", external_required="5.2605")
        if epoch == 5:
            resources.update(local_required="15.7815", additional_hold="5.292", effective_hold="21.042")
        else:
            resources.update(additional_hold="5.27625", effective_hold="21.02625")
    if gone:
        restrictions.insert(0, "MISSING_EXTERNAL_ORDER")
    projection = dict(scope=scope, source=source, observed_at_ms=current["scan"]["wallet"]["updateTime"],
                      open_orders_complete=True, history_proven=False, bounded=False, restrictions=restrictions,
                      matched_local_orders=local, uncertain_local_orders={}, external_orders=[external],
                      resources=dict(USDT=resources), basis=dict(local_orders=local, unbound_local=0,
                          assets=dict(USDT=dict(total="10000", reserved="15.76575"))))
    if gone:
        _fields("missing fee floor", current, carry_rule="MISSING_FEE_PEAK_V1")
        projection["missing_fee_floors_bps"] = {_digest(key(extra)): 20 if epoch >= 5 else 10}
    _fields("outside debit", current, source=source, projection_digest=_digest(projection))
    print("PASS external 9904, 5.25 principal, fee", resources["external_fee"],
          "effective hold", resources["effective_hold"], "missing", gone, flush=True)
