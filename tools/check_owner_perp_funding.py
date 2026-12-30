"""Two controlled perpetual books, opposing income and stopped recovery on loopback."""
from decimal import Decimal
from hashlib import sha256
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch

from check_owner_perp import Wallet, demo, exercise
from check_owner_reuse import cli, database, read, save, stop_test_supervisor, wait_for, witness


def flat_worker_exit(out, process, before, contract):
    """Prove the legacy Worker fault belongs to the original scoped STOP, before the crash."""
    report = wait_for(lambda: read(out/"supervisor-report.json"),
                      lambda r: r["components"]["worker"].get("process_state") == "EXITED", seconds=5)
    assert process.poll() is None and report["pid"] == before["pid"] == process.pid
    assert report["launch_id"] == before["launch_id"] and report["state"] == "BLOCKED"
    worker = report["components"]["worker"]
    assert worker["pid"] == before["components"]["worker"]["pid"] and worker["exit_code"] == 1
    service = report["components"]["service"]
    assert service["pid"] == before["components"]["service"]["pid"]
    assert service["status"] == "READY" and not service.get("process_state")
    records = (out/"service-status.management.log").read_text(encoding="utf-8").splitlines()
    stop, = [r for r in map(json.loads, records) if r.get("type") == "STRATEGY_STOP" and r["strategy"] == "s"]
    assert stop["command_id"] == "flat-" + contract and stop["durable_ack"] is True
    assert stop["worker_session_detached"] is True and stop["worker_transport_closed"] is True
    assert stop["final_negotiation"] is False and stop["final_stop"] is None
    assert stop["worker_exit_confirmed"] is False
    message, = (out/"worker.log").read_text(encoding="utf-8").splitlines()
    assert message == "myrmeon-strategy-worker failed: conflict: WORKER_INPUT_EOF", message
    print("Original BTC Worker", worker["pid"], "exited 1 before Supervisor cut after scoped STOP.",
          message, "No final checkpoint negotiation.", flush=True)
    return dict(supervisor_pid=process.pid, service_pid=service["pid"], worker_pid=worker["pid"],
                exit_code=worker["exit_code"], diagnostic=message, strategy_stop=stop, replacements=[])


class IncomeWallet(Wallet):
    def reject_order(self, ordinal, params):
        if ordinal in (4, 5) and ("--flat" in sys.argv or "--refuse-btc" in sys.argv):
            assert self.product == "PERP" and params["symbol"] == "BTCUSDT"
            assert params["side"] == "SELL" and params["reduceOnly"] == "true"
            assert Decimal(params["quantity"]) == 1 and len(self.orders) == 3
            assert self.inventory()[1]["ETHUSDT"][0] == 0
            assert params["positionSide"] == "BOTH" and params["timeInForce"] == "IOC"
            if "--flat" in sys.argv:
                assert ordinal == 4
                return False
        return super().reject_order(ordinal, params)

    def exit_symbol(self, ordinal):
        if "--flat" in sys.argv:
            assert ordinal in (1, 2)
            return ("ETHUSDT", "BTCUSDT")[ordinal - 1]
        return super().exit_symbol(ordinal)

    published = ()
    queries = ()

    def publish(self, payments):
        with self.lock:
            # Withholding a history row never reverses cash already posted.
            if not hasattr(self, "posted"):
                self.posted = {}
            for row in payments:
                assert self.posted.setdefault(row["tranId"], row) == row
            self.published = tuple(payments)

    def inventory(self):
        balance, axes = super().inventory()
        return balance + sum(Decimal(p["income"]) for p in getattr(self, "posted", {}).values()), axes

    def snapshot(self):
        # The account reports zero open P&L. Mark each open leg at entry.
        cash, axes = self.inventory()
        return cash, sum(q*b/5 for q, b in axes.values()), [
            dict(symbol=s, positionSide="BOTH", positionAmt=str(q), markPrice=str(b))
            for s, (q, b) in axes.items() if q]

    history_fault = None

    def native_history(self, symbol):
        assert symbol in self.symbols
        entries = [(o, fills) for o, fills in self.orders.values() if o["symbol"] == symbol]
        orders = sorted((o for o, _ in entries), key=lambda o: o["orderId"])
        trades = sorted((t for _, fills in entries for t in fills), key=lambda t: t["id"])
        if self.history_fault == "common-omission" and symbol == "ETHUSDT":
            assert len(orders) == len(trades) == 1
            return [], []
        if self.history_fault == "reindexed-fee" and symbol == "ETHUSDT":
            # Page and manifest agree with one another but conflict with the
            # recorded fill. The peer's wallet and original tape never change.
            trade, = trades
            trades = [dict(trade, commission=format(Decimal(trade["commission"]) * 2, "f"))]
        return orders, trades

    def manifest(self):
        def digest(rows):
            assert len(rows) < 1000
            return sha256(json.dumps(rows, sort_keys=True, separators=(",", ":")).encode()).hexdigest()

        # Independently enumerate both peer symbols even when the restored
        # Journal does not mention either order. Paired faults change both views.
        symbols = []
        for symbol in sorted(self.symbols):
            orders, trades = self.native_history(symbol)
            symbols.append(dict(symbol=symbol, orders_sha256=digest(orders), trades_sha256=digest(trades)))
        return dict(schema="controlled-usdm-history/1", symbols=symbols)

    def route(self, method, path, params):
        if method == "GET" and "--reverse-history" in sys.argv:
            if path == "/fapi/v3/account":
                status, account = super().route(method, path, params)
                return status, dict(account, controlledHistory=self.manifest())
            if path == "/fapi/v1/allOrders" or (path == "/fapi/v1/userTrades" and "orderId" not in params):
                orders_page = path == "/fapi/v1/allOrders"
                cursor = "orderId" if orders_page else "fromId"
                assert set(params) - {"recvWindow", "timestamp"} == {"symbol", cursor, "limit"}
                assert params[cursor] == "0" and params["limit"] == "1000"
                orders, trades = self.native_history(params["symbol"])
                if params["symbol"] == "ETHUSDT":
                    if orders_page and self.history_fault == "missing-order":
                        assert len(orders) == 1
                        return 200, []
                    if not orders_page and self.history_fault == "changed-fee":
                        trade, = trades
                        return 200, [dict(trade, commission=format(Decimal(trade["commission"]) * 2, "f"))]
                return 200, orders if orders_page else trades
        if method == "GET" and path == "/fapi/v1/income":
            assert params["incomeType"] == "FUNDING_FEE" and params["limit"] == "100"
            assert params["page"] == "1"
            start, end = int(params["startTime"]), int(params["endTime"])
            rows = [r for r in self.published if start <= r["time"] <= end]
            self.queries += ((start, end, [r["tranId"] for r in rows]),)
            return 200, rows
        return super().route(method, path, params)


def pair(first, debit="-2"):
    timestamp = time.time_ns() // 1_000_000
    return [dict(tranId=first + i, incomeType="FUNDING_FEE", symbol=symbol,
                 income=value, asset="USDT", time=timestamp)
            for i, (symbol, value) in enumerate([("BTCUSDT", "2"), ("ETHUSDT", debit)])]


class Funding:
    def __init__(self, db, flatten=False):
        self.db = db
        self.flatten = flatten
        self.executions = []

    def wallet(self, *args, **kwargs):
        peer = IncomeWallet(*args, **kwargs)
        if "--reverse-history" in sys.argv:
            def capture(order, trade):
                # Serialize now. No mutable reference to the history store survives.
                self.executions.append(json.dumps([order, trade], sort_keys=True, separators=(",", ":")))
            peer.execution_observer = capture
        return peer

    def seal_executions(self, svc, peer, count):
        from check_perp_order_loss import retain
        from spot_archive_custody import digest

        with peer.lock:
            captured = [json.loads(entry) for entry in self.executions]
            writes = [e for e in peer.tape if e["method"] == "POST"]
            assert len(captured) == len(writes) == count
            assert [e["response_status"] for e in writes] == [200, 503] + [200] * (count - 2)
            assert all(e["authenticated"] for e in writes)
            for (order, trade), event in zip(captured, writes, strict=True):
                assert order["clientOrderId"] == event["params"]["newClientOrderId"]
                assert order["symbol"] == trade["symbol"] == event["params"]["symbol"]
                assert order["orderId"] == trade["orderId"]
        assert {order["symbol"] for order, _ in captured} == {"BTCUSDT", "ETHUSDT"}
        symbols = []
        for symbol in ("BTCUSDT", "ETHUSDT"):
            entries = [(o, t) for o, t in captured if o["symbol"] == symbol]
            symbols.append(dict(symbol=symbol,
                orders_sha256=digest(sorted((o for o, _ in entries), key=lambda o: o["orderId"])),
                trades_sha256=digest(sorted((t for _, t in entries), key=lambda t: t["id"]))))
        domain = svc["domain"]
        original = dict(schema="controlled-usdm-executions/1", venue=domain["venue"], account=domain["account"],
                        quote=svc["quote"], risk_domain=domain["risk_domain"], logical_run=svc["logical_run"],
                        symbols=symbols)
        pin = digest(original)
        retain(evidence_dir, "execution-custody", dict(original=original, executions=captured, pin=pin))
        print("SEALED before writer loss", count, "executions including lost ACK", pin, flush=True)
        return pin

    def verify(self, out, svc, peer, process, control, close_contract):
        assert svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
        stream = "domain:" + svc["domain"]["domain_id"]
        assert svc["perp"]["initial_margin_bps"] == 2000
        assert svc["allocations"] == [dict(strategy="s", asset="USDT", amount="2000")]
        principal = Decimal("2000")
        # Freeze the two peer fills before any income. Derive each cost directly
        # from the trade, independently of Service cash and the peer wallet view.
        owners = {"BTCUSDT": "s", "ETHUSDT": "extra"}
        entries = {}
        with peer.lock:
            for client, (order, fills) in peer.orders.items():
                trade, = fills
                owner = owners[order["symbol"]]
                assert owner not in entries and order["side"] == "BUY"
                price, qty, fee = (Decimal(trade[k]) for k in ("price", "qty", "commission"))
                assert price > 0 and qty == 1 and fee > 0 and trade["commissionAsset"] == "USDT"
                margin = price * qty / 5
                entries[owner] = SimpleNamespace(client=client, trade=str(trade["id"]), price=price,
                    qty=qty, fee=fee, margin=margin, free=principal-margin-fee)
        assert set(entries) == {"s", "extra"}
        btc, eth = entries["s"], entries["extra"]
        opening_wallet = Decimal(svc["balances"]["USDT"])
        idle = opening_wallet - 2 * principal
        assert idle == 6000

        def windows():
            cursor = self.db.cursor()
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND payload->'payload'->>'disposition'='USD_M_FUNDING_WINDOW'
                ORDER BY epoch,sequence""", (stream,))
            return [dict(row["payload"], sequence=row["sequence"]) for row, in cursor.fetchall()]

        exits = {}
        rejected = []
        checks = []
        adjustment = Decimal("0.5") if self.flatten else Decimal(0)

        def terminal_rows():
            cursor = self.db.cursor()
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND payload->>'type'='ORDER_TERMINAL'
                ORDER BY epoch,sequence""", (stream,))
            return [row for row, in cursor.fetchall()]

        def verify_refusals():
            if not rejected:
                return
            rows = [r for r in terminal_rows() if r["payload"]["state"] == "REJECTED"]
            assert len(rows) == 2 and rows[0]["sequence"] < rows[1]["sequence"], rows
            for event, client in zip(rows, rejected):
                terminal = event["payload"]
                report = terminal["report"]
                assert event["strategy_instance"] == "s" and terminal["filled_qty"] == "0"
                assert report["client_order_id"] == client and report["instrument"] == "BTCUSDT", report
                assert report["provenance"] == "binance:reject:-1013:INVALID_REQUEST", report
                assert report["native_trade_id"] is None and Decimal(report["fee"]) == 0
            print("PASS unique BTC rejections matched Journal", [r["sequence"] for r in rows], flush=True)

        def close(owner, contract):
            symbol = "BTCUSDT" if owner == "s" else "ETHUSDT"
            entry = entries[owner]
            def operation(action, **fields):
                path = out/"exit.json"
                save(path, dict(operation=action, contract=contract, **fields))
                return control("--config", str(out/"control.json"), "--action", "operator-contract",
                               "--request", str(path), "--command-id", secrets.token_hex(16))

            initial = operation("STATUS")
            assert initial["exit_supported"] and not initial["stopped"]
            operation("CLOSE_AND_STOP", revision=initial["revision"])
            if owner == "s" and "--refuse-btc" in sys.argv:
                state = wait_for(lambda: operation("STATUS"),
                    lambda s: s["attempts"] == 2 and s["orders_state"] == "CLEAR", seconds=27)
                assert not state["retirement_verified"] and state["position_count"] == 1
                assert Decimal(state["positions"][0]["quantity"]) == 1
                assert Decimal(state["positions"][0]["margin"]) == btc.margin
                with peer.lock:
                    assert len(peer.submitted) == 5 and len(peer.orders) == 3
                    refused = [event for event in peer.tape if event["method"] == "POST"][3:]
                    assert len(refused) == 2 and all(event["response_status"] == 400
                        and event["response"]["code"] == -1013 and event["params"]["symbol"] == "BTCUSDT"
                        and event["params"]["reduceOnly"] == "true" for event in refused)
                    for event in refused:
                        params = event["params"]
                        assert params["side"] == "SELL" and params["positionSide"] == "BOTH"
                        assert params["timeInForce"] == "IOC" and Decimal(params["quantity"]) == btc.qty
                        rejected.append(params["newClientOrderId"])
                    assert len(set(rejected)) == 2 and set(rejected) == peer.submitted - set(peer.orders)
                verify_refusals()
                print("PASS both BTC exits refused, position retained, margin", btc.margin, flush=True)
                return
            wait_for(lambda: operation("STATUS"), lambda s: s["stopped"] and s["retirement_verified"], seconds=27)
            with peer.lock:
                assert len(peer.submitted) == len(peer.orders) == 3 + len(exits)
                sale, = [(client, order, fills) for client, (order, fills) in peer.orders.items()
                         if order["side"] == "SELL" and order["symbol"] == symbol]
                client, order, (fill,) = sale
                assert order["reduceOnly"] is True
                qty, price, fee = (Decimal(fill[k]) for k in ("qty", "price", "commission"))
                assert qty == entry.qty and price > 0 and fee > 0 and fill["commissionAsset"] == "USDT"
                assert peer.inventory()[1]["ETHUSDT"][0] == 0
                assert peer.inventory()[1]["BTCUSDT"][0] == int(owner == "extra")
                exits[owner] = SimpleNamespace(client=client, trade=str(fill["id"]), price=price, fee=fee,
                                              gross=qty*(price-entry.price))
                print("PASS funded reduce-only sale", symbol, entry.price, price, "margin released",
                      entry.margin, "opening/closing fees", entry.fee, fee, flush=True)

        def check_fills():
            cursor = self.db.cursor()
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND payload->>'type'='FILL_APPLIED'""", (stream,))
            events = [r[0] for r in cursor.fetchall()]
            assert len(events) == 2 + len(exits)
            expected = {btc.client, eth.client}
            expected.update(sale.client for sale in exits.values())
            assert {e["payload"]["client_order_id"] for e in events} == expected
            for event in events:
                entry = entries[event["strategy_instance"]]
                closing = exits.get(event["strategy_instance"])
                fill = event["payload"]
                settlement = fill["perp_settlement"]
                if closing and fill["client_order_id"] == closing.client:
                    closing.sequence = event["sequence"]
                    assert fill["native_trade_id"] == closing.trade and settlement["flat"]
                    for key, value in dict(margin_added=0, margin_released=entry.margin, fee=closing.fee,
                                           realized_pnl=closing.gross, position_qty_after=0, entry_price_after=0).items():
                        assert Decimal(settlement[key]) == value, (key, settlement[key], value)
                    continue
                assert fill["client_order_id"] == entry.client and fill["native_trade_id"] == entry.trade
                assert not settlement["flat"]
                for key, value in dict(margin_added=entry.margin, margin_released=0, fee=entry.fee,
                                       realized_pnl=0, position_qty_after=entry.qty,
                                       entry_price_after=entry.price).items():
                    assert Decimal(settlement[key]) == value, (key, settlement[key], value)

        def primary(section):
            response = control("history-live", str(out), section, "0", "25")
            assert response["source"] == "journal" and response["journal_stream"] == stream
            assert response["mode"] == "LIVE_CONTROLLED" and response["strategy_id"] == "s"
            return response["data"]

        def secondary():
            path = out/"capital-status.json"
            save(path, dict(action="STATUS"))
            response = control("--config", str(out/"control.json"), "--action", "capital",
                               "--principal", "private-operator", "--request", str(path),
                               "--command-id", secrets.token_hex(16))
            state = response["capital"]
            assert state["projection"] == "DURABLE"
            book, = state["allocations"]
            assert book["strategy_id"] == "extra" and book["principal"] == "2000"
            return Decimal(book["free_cash"]), Decimal(book["deployed_capital"])

        def verify_books(amount):
            check_fills()
            verify_refusals()
            net_funding = adjustment if amount else Decimal(0)
            debit = net_funding - amount
            # The static book exposes assets and positions through Journal replay.
            # The contract exposes durable free cash and deployed margin via capital.
            balances = primary("assets")["balances"]
            quote, = [row for row in balances if row["asset"] == "USDT"]
            for row in balances:
                assert Decimal(row["reserved"]) == Decimal(row.get("settlement_due", "0")) == 0
                assert row["asset"] == "USDT" or Decimal(row["free"]) == 0
            position, = primary("positions")
            assert position["product"] == "PERPETUAL" and position["instrument"] == "BTCUSDT"
            primary_exit = exits.get("s")
            assert position["fill_count"] == 1 + int(bool(primary_exit))
            for key, value in dict(qty=0 if primary_exit else btc.qty,
                                   entry_price=0 if primary_exit else btc.price,
                                   realized_pnl=primary_exit.gross if primary_exit else 0,
                                   open_entry_fees=0 if primary_exit else btc.fee,
                                   fees_paid=btc.fee + (primary_exit.fee if primary_exit else 0)).items():
                assert Decimal(position[key]) == value, (key, position[key], value)
            btc_free, btc_margin = Decimal(quote["free"]), Decimal(position["margin"])
            eth_free, eth_margin = secondary()
            def expected_cash(name, payment):
                opening = entries[name]
                sale = exits.get(name)
                if sale:
                    return principal - opening.fee + payment + sale.gross - sale.fee, Decimal(0)
                return opening.free + payment, opening.margin
            assert (btc_free, btc_margin) == expected_cash("s", amount), (btc_free, btc_margin)
            assert (eth_free, eth_margin) == expected_cash("extra", debit), (eth_free, eth_margin)
            wallet, margin, axes = peer.snapshot()
            assert btc_margin + eth_margin == margin
            assert {row["symbol"] for row in axes} == {sym for sym, name in owners.items() if name not in exits}
            exit_flow = sum(sale.gross - sale.fee for sale in exits.values())
            assert idle + btc_free + eth_free + margin == wallet == opening_wallet - btc.fee - eth.fee + exit_flow + net_funding
            status = control("--config", str(out/"control.json"), "--action", "status",
                             "--performance", "historical")
            rows = {row["strategy"]: row for row in status["strategy_performance"]}
            assert len(status["strategy_performance"]) == 2 and set(rows) == {"s", "extra"}
            for name, expected in [("s", amount), ("extra", debit)]:
                row = rows[name]
                assert row["quote_asset"] == "USDT" and row["realized_pnl_status"] == "VALUED", row
                assert row["unavailable_reasons"] == []
                closing = exits.get(name)
                buy = entries[name].fee if closing else Decimal(0)
                sell = closing.fee if closing else Decimal(0)
                gross = closing.gross if closing else Decimal(0)
                net = gross - buy - sell + expected
                for key, value in dict(fees_paid=entries[name].fee + sell, gross_realized_pnl=gross,
                                       realized_buy_fees=buy, realized_sell_fees=sell, realized_fees=buy+sell,
                                       funding_cashflow=expected, net_realized_pnl=net, realized_pnl=net).items():
                    assert Decimal(row[key]) == value, (name, key, row[key], value)
            if len(exits) == 2:
                total_net = sum(Decimal(row["net_realized_pnl"]) for row in rows.values())
                assert wallet == opening_wallet + total_net and margin == 0 and not axes
                print("PASS fully flat, wallet", wallet, "net", total_net, "BTC/ETH",
                      rows["s"]["net_realized_pnl"], rows["extra"]["net_realized_pnl"], flush=True)
            print("PASS BTC Journal free/margin", btc_free, btc_margin, "ETH capital free/deployed",
                  eth_free, eth_margin, "funding", amount, debit, "ETH gross/fees/net",
                  gross, buy+sell, net, flush=True)
            checks.append(dict(wallet=str(wallet), margin=str(margin), funding=[str(amount), str(debit)],
                               free=[str(btc_free), str(eth_free)], performance=rows))
            return eth_free

        def deferred():
            path = out/"service-status.management.log"
            return [r for r in path.read_text(encoding="utf-8").splitlines()
                    if "CAPITAL_USDM_FUNDING_DEFERRED" in r] if path.exists() else []

        def keys(window):
            return [int(r["id"]) for r in window["rows"]]

        def applied(ids, amount, minimum=2):
            rows = wait_for(windows, lambda data: sum(keys(row) == ids for row in data) >= minimum, seconds=12)
            free = verify_books(amount)
            assert all(r["funding_coverage"] == "native-overlap/1" for r in rows)
            assert all(a["through_ms"] < b["through_ms"] for a, b in zip(rows, rows[1:]))
            for row in rows:
                if not keys(row):
                    continue
                assert keys(row) in ([11, 12], [11, 12, 13, 14])
                prior = [sale for sale in exits.values() if row["sequence"] > sale.sequence]
                assert row["venue_flat"] == (len(prior) == 2)
                cash = opening_wallet - btc.fee - eth.fee + adjustment
                cash += sum(sale.gross - sale.fee for sale in prior)
                assert Decimal(row["wallet"]) == cash
            assert Decimal(rows[-1]["wallet"]) == peer.snapshot()[0]
            if len(exits) == 2:
                assert rows[-1]["venue_flat"] and rows[-1]["sequence"] > exits["s"].sequence
                print("PASS complete funding after last fill", exits["s"].sequence,
                      "at window", rows[-1]["sequence"], flush=True)
            print("PASS durable windows", ids, "ETH free", free, flush=True)
            return rows

        def omitted(replacements, amount):
            previous = len(deferred())
            query_start = len(peer.queries)
            peer.publish(replacements)
            reason = "incomplete or ambiguous USD-M funding overlap"
            errors = wait_for(deferred, lambda data: sum(reason in r for r in data[previous:]) >= 2,
                              seconds=12)
            cuts = [end for _, end, ids in peer.queries[query_start:] if ids == [r["tranId"] for r in replacements]]
            assert len(cuts) >= 2 and max(r["through_ms"] for r in windows()) < min(cuts)
            free = verify_books(amount)
            print("PASS omitted history deferred", len(errors) - previous, "ETH free", free, flush=True)

        try:
            verify_books(0)
            first = pair(11, "-1.5" if self.flatten else "-2")
            peer.publish(first)
            applied([11, 12], 2)
            second = pair(13)
            omitted(second, 2)
            complete = first + second
            # Unordered rows and an exact repeat must neither create a second posting
            # nor hide a missing payment on the other strategy.
            peer.publish(list(reversed(complete)) + first)
            applied([11, 12, 13, 14], 4)
            assert all(not keys(r) or keys(r) in ([11, 12], [11, 12, 13, 14]) for r in windows())
            assert len(peer.submitted) == len(peer.orders) == 2
            worker_exit = None
            stale = None
            if close_contract:
                close("extra", close_contract)
                count = sum(keys(row) == [11, 12, 13, 14] for row in windows())
                applied([11, 12, 13, 14], 4, count + 1)
                if self.flatten or "--refuse-btc" in sys.argv:
                    if self.flatten:
                        before_close = read(out/"supervisor-report.json")
                        assert before_close["state"] == "READY" and not (out/"worker.log").read_bytes()
                        assert read(out/"worker.json")["strategy_id"] == "s"
                        with peer.lock:
                            stale = dict(balances=peer.holdings(), positions=peer.axes(), cutoff_ns=time.time_ns())
                    close("s", svc["execution_risk"]["manual_operator"])
                    count = sum(keys(row) == [11, 12, 13, 14] for row in windows())
                    applied([11, 12, 13, 14], 4, count + 1)
            if self.flatten:
                worker_exit = flat_worker_exit(out, process, before_close, svc["execution_risk"]["manual_operator"])
                original_log = (out/"worker.log").read_bytes()
            reverse = "--reverse-history" in sys.argv
            if reverse:
                os.environ["MYRMEON_RV1_USDM_EXECUTIONS"] = self.seal_executions(svc, peer, 2 + len(exits))
            stop_test_supervisor(process)
            order_loss = "--order-loss" in sys.argv
            # Preserve the full exchange tape separately. Without a configured
            # tape file the Service must use native order observations.
            observed = out / "peer-copy" if order_loss or reverse else out
            if order_loss or reverse:
                observed.mkdir()
            witness(observed, svc, peer)
            evidence = read(observed/"peer-account.json")
            def peer_payments():
                # Peer pages can be out of order and contain exact repeats.
                by_id = {}
                for row in peer.published:
                    assert by_id.setdefault(row["tranId"], row) == row
                ordered = sorted(by_id.values(), key=lambda r: (r["time"], r["tranId"]))
                assert ordered == complete
                return ordered

            evidence["settlements"] = [dict(kind="FUNDING", id=str(row["tranId"]),
                instrument=row["symbol"], asset=row["asset"], amount=row["income"],
                at_ns=row["time"] * 1_000_000) for row in peer_payments()]
            save(out/"peer-account.json", evidence)
            writes = [event for event in peer.tape if event["method"] != "GET"]
            assert len(writes) == 2 + len(exits) + 2 * int("--refuse-btc" in sys.argv)
            original = subprocess.Popen
            if stale:
                assert stale["positions"] != evidence["positions"]
                assert stale["cutoff_ns"] < evidence["cutoff_ns"]
                save(out/"peer-account.json", dict(evidence, **stale,
                     coverage=dict(from_ns=0, through_ns=stale["cutoff_ns"], complete=True)))
            history_loss = "--history-loss" in sys.argv
            rejected_pages = []
            start_epoch = 2
            if order_loss:
                from check_perp_order_loss import probe
                start_epoch = probe(out, svc, peer, control, stream, self.db, evidence, evidence_dir, reverse)
            first_restore = 6 if history_loss else 3 if stale else start_epoch
            for epoch in range(start_epoch, first_restore + 3):
                # Leave the pre-sale page on disk for the first flat restart.
                # The loss controls require a fresh cutoff on each rejected page.
                if (epoch == first_restore + 2 or (stale and epoch == first_restore)
                        or (history_loss and epoch <= first_restore)):
                    with peer.lock:
                        assert peer.holdings() == evidence["balances"]
                        assert peer.axes() == evidence["positions"]
                        assert len(peer.orders) == 2 + len(exits)
                        assert [event for event in peer.tape if event["method"] != "GET"] == writes
                        assert peer_payments() == complete
                        current = time.time_ns()
                        evidence.update(cutoff_ns=current, coverage=dict(
                            from_ns=0, through_ns=current, complete=True))
                        page = evidence
                        if history_loss and epoch < first_restore:
                            # Keep both positions, both margins, cash, trade tape and
                            # current coverage. Only the funding identities change.
                            assert len(evidence["positions"]) == 2 and len(evidence["settlements"]) == 4
                            payments = evidence["settlements"]
                            if epoch <= 3:
                                replacements = [] if epoch == 2 else [
                                    dict(p, id=str(int(p["id"]) + 20)) for p in payments]
                                expected = [f'previously confirmed settlement ["FUNDING","{n}"] outside witness history'
                                            for n in range(11, 15)]
                            elif epoch == 4:
                                replacements = payments + [dict(p, id="0" + p["id"]) for p in payments[:2]]
                                expected = ["funding batch: conflict: noncanonical USD-M funding identity"]
                            else:
                                # A valid first row must not leak into the Journal if
                                # the second belongs to a different margin book.
                                replacements = payments + [dict(payments[0], id="31"),
                                                           dict(payments[1], id="32", strategy="unrelated")]
                                expected = ["funding batch: conflict: funding lacks a unique margin owner"]
                            page = dict(evidence, settlements=replacements)
                        save(out/"peer-account.json", page)
                before = len(peer.tape)
                restarted = []

                def spawn(cmd, *a, **kw):
                    child = original(cmd, *a, **kw)
                    if Path(cmd[0]).stem == "myrmeon-supervisor":
                        restarted.append(child)
                    return child

                try:
                    try:
                        with patch.object(subprocess, "Popen", spawn):
                            cli["resume_owner"](out)
                    except ValueError as error:
                        assert "VENUE_RECONCILIATION_INCOMPLETE" in str(error), str(error)
                        if history_loss and epoch < first_restore:
                            report = read(out/"service-status.recovery.json")
                            assert report["current_epoch"] == epoch and not report["reconciled_in_memory"]
                            assert report["account_history_floor_ns"] <= current <= report["observation_utc_ns"]
                            assert sorted(report["witness_differences"]) == expected, report["witness_differences"]
                            assert [event for event in peer.tape if event["method"] != "GET"] == writes
                            cursor = self.db.cursor()
                            cursor.execute("""SELECT count(*) FROM myrmeon_journal.journal_events
                                WHERE stream_id=%s AND payload->'payload'->>'disposition'='ACCOUNT_SETTLEMENT'
                                AND payload->'payload'->'settlement'->>'kind'='FUNDING'""", (stream,))
                            assert cursor.fetchone()[0] == 0
                            rejected_pages.append(dict(epoch=epoch, page=page, differences=report["witness_differences"]))
                            print("PASS blocked funding history", epoch, "IDs", [r["id"] for r in replacements],
                                  expected[0], "same cash and margin, zero new settlement or write", flush=True)
                            continue
                        assert epoch in (first_restore - 1, first_restore + 1)
                        report = read(out/"service-status.recovery.json")
                        assert report["current_epoch"] == epoch and not report["reconciled_in_memory"]
                        assert report["account_history_floor_ns"] > read(out/"peer-account.json")["cutoff_ns"], report["witness_differences"]
                        assert report["witness_differences"] == [
                            "ACCOUNT_WITNESS: cutoff does not cover the observed venue history at recovery"]
                        assert [event for event in peer.tape if event["method"] != "GET"] == writes
                        if reverse:
                            from check_perp_order_loss import check_history, retain
                            reads = check_history(peer, before, report)
                            retain(evidence_dir, f"stale-{epoch}", dict(history=report["usdm_history"],
                                   reads=reads, differences=report["witness_differences"]))
                        print("PASS stale witness blocked at epoch", epoch, "before last sale" if epoch < first_restore else "after funding", flush=True)
                        continue
                    ready = read(out/"service-ready.json")
                    if history_loss and epoch < first_restore:
                        print("Unexpected recovery with missing funding", epoch, ready["reconciled_in_memory"],
                              "stopped", ready["stopped"], "IDs", [r["id"] for r in replacements], flush=True)
                    assert epoch in (first_restore, first_restore + 2)
                    assert ready["restore_epoch"] == epoch and ready["reconciled_in_memory"] and ready["stopped"]
                    assert len(restarted) == 1 and restarted[0].poll() is None
                    verify_books(4)
                    if order_loss or reverse:
                        from check_perp_order_loss import confirm
                        confirm(out, svc, control, epoch, evidence_dir, peer, before, reverse)
                    if epoch == first_restore:
                        omitted(second, 4)
                        count = sum(keys(row) == [11, 12, 13, 14] for row in windows())
                        peer.publish(complete)
                        applied([11, 12, 13, 14], 4, count + 1)
                    assert [event for event in peer.tape if event["method"] != "GET"] == writes
                    print("PASS stopped epoch", epoch, "same funding, no writes", flush=True)
                finally:
                    try:
                        if worker_exit and sys.exc_info()[0] is None:
                            child, = restarted
                            current = read(out/"supervisor-report.json")
                            assert current["pid"] == child.pid and "worker" not in current["components"]
                            assert (out/"worker.log").read_bytes() == original_log
                            worker_exit["replacements"].append(dict(epoch=epoch, supervisor_pid=child.pid,
                                                                   components=sorted(current["components"])))
                    finally:
                        for child in restarted:
                            stop_test_supervisor(child)
            if worker_exit:
                assert [row["epoch"] for row in worker_exit["replacements"]] == [2, 3, 4, 5]
                print("PASS account-only epochs 2-5, no replacement Worker, original fault unchanged", flush=True)
                if evidence_dir:
                    with (evidence_dir/"worker-exit.json").open("x", encoding="utf-8") as f:
                        json.dump(worker_exit, f, sort_keys=True, indent=2)
            if evidence_dir:
                cursor = self.db.cursor()
                cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                    WHERE stream_id=%s AND payload->>'type'='FILL_APPLIED'
                    ORDER BY epoch,sequence""", (stream,))
                fills = [row for row, in cursor.fetchall()]
                # Retain only economic evidence. Exclude transport and control material.
                requests = [dict(order={k: e["params"][k] for k in (
                    "newClientOrderId", "symbol", "side", "positionSide", "type", "timeInForce",
                    "quantity", "price", "reduceOnly")}, status=e["response_status"],
                    code=e["response"].get("code")) for e in writes]
                hashes = {p.name: sha256(p.read_bytes()).hexdigest() for p in args.bin_dir.glob("*.exe")}
                with (evidence_dir/"economics.json").open("x", encoding="utf-8") as f:
                    json.dump(dict(requests=requests, fills=fills, terminals=terminal_rows(), windows=windows(),
                                   payments=complete, checks=checks, binaries=hashes,
                                   rejected_pages=rejected_pages), f, sort_keys=True, indent=2)
        except Exception:
            if (out/"service-status.recovery.json").exists():
                print("Differences", read(out/"service-status.recovery.json").get("witness_differences", []))
            print("Observed windows", [keys(r) for r in windows()][-8:], "queries", peer.queries[-6:],
                  "deferred", deferred()[-2:], flush=True)
            raise


if __name__ == "__main__":
    evidence_dir = None
    if len(sys.argv) >= 5 and sys.argv[-2] == "--evidence":
        evidence_dir = Path(sys.argv[-1]).resolve()
        del sys.argv[-2:]
    modes = [[], ["--history-loss"], ["--order-loss"], ["--exit", "--secondary"]]
    modes.extend(["--exit", "--secondary", flag] for flag in ("--flat", "--refuse-btc"))
    modes.extend([["--order-loss", "--reverse-history"], ["--exit", "--secondary", "--flat", "--reverse-history"]])
    if len(sys.argv) < 3 or sys.argv[3:] not in modes or not __debug__:
        raise SystemExit("Use check_owner_perp_funding.py BIN_DIR PG_BIN [--history-loss|--order-loss [--reverse-history]|--exit --secondary [--flat [--reverse-history]|--refuse-btc]] [--evidence NEW_DIR] with assertions enabled")
    args = SimpleNamespace(bin_dir=Path(sys.argv[1]).resolve(), pg_bin=Path(sys.argv[2]).resolve(),
                           pool_fixture=True, shared_exit="--exit" in sys.argv, second_spot=True)
    if evidence_dir:
        evidence_dir.mkdir()
    with tempfile.TemporaryDirectory() as folder:
        # Hold the final synthetic bid inside both strategies' entry ranges.
        # A late Worker should still see an eligible quote after the startup burst.
        # Keep BTC above its entry threshold while the second contract enters.
        # Both pre-order audit heads must come from real transactions.
        lead = (103,) * 8 if "--order-loss" in sys.argv and "--reverse-history" in sys.argv else ()
        with database(Path(folder), args.pg_bin) as db, patch.object(demo, "BIDS", lead + (103, 100, 99)):
            if "--order-loss" in sys.argv:
                from check_perp_order_loss import observe_commits
                observe_commits(db)
            exercise(args, Path(folder), funding=Funding(db, flatten="--flat" in sys.argv))
