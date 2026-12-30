"""Worker-driven native Spot disputes. Only the isolated loopback harness calls this module."""
from decimal import Decimal
import json
import time

NATIVE_SCHEMA = "myrmeon-native-independent-spot-order/7"
CONTROLLED_SCHEMA = "myrmeon-controlled-independent-spot-sale/4"
BTC, ETH = "BTCUSDT", "ETHUSDT"
DENIALS = {"race-cross", "equal", "worse", "manual-bid", "manual-ask", "fee-short", "risk-short",
           "missing-page", "unknown-originals", "late-fill"}
DISPUTE_CASES = DENIALS | {"same-sell", "same-buy", "cross-buy", "same-ioc", "same-ioc-sell",
                           "same-multi", "race-buy", "fresh-cut"}


def require(value, context):
    if not value:
        raise AssertionError(context)


def reads(tape, path, symbol=None):
    return [e for e in tape if e["raw_request_line"].startswith(f"GET /api/v3/{path}?")
            and (symbol is None or e["params"].get("symbol") == symbol)]


def audit_bound_history(proof, svc, installation, symbols, digest, prefix):
    # These are separate writer facts. Each must match its original sealed
    # Journal receipt before it can be excluded from the venue checksum.
    sealed = [e["payload"] for e in prefix if e["type"] == "TRANSPORT_INSTALLED"
              and e["payload"]["kind"] == "PROVEN_NOT_SENT"]
    require(proof.get("unsent_facts", []) == sorted(sealed, key=lambda fact: fact["logical_order_id"]),
            "unbound no-send facts")
    raw = {k: v for k, v in proof.items()
           if k not in {"history_commitment", "reference_price", "position_mark", "deadline_ns", "unsent_facts"}}
    require(proof["schema"] == NATIVE_SCHEMA and digest(raw) == proof["history_commitment"]
            and proof["account"] == svc["domain"]["account"] == "local-history"
            and proof["uid"] == 7819 and proof["revision"] == 1 and proof["lane"] == digest(svc)
            and proof["deadline_ns"] == installation["deadline_mono_ns"] > proof["observed_ns"]
            and proof["reference_price"] in ("99", "100", "101", "102", "103")
            and proof["position_mark"] in ("99", "100", "101", "102", "103")
            and sorted(p["symbol"] for p in proof["history"]) == sorted(symbols),
            "unbound order history")
    require(len([r for r in proof["orders"] if r["symbol"] == BTC and r["side"] == "BUY"
                 and r["price"] == "100" and r["origQty"] == "0.1"
                 and r["clientOrderId"].startswith("external-")]) == 2, "uncovered A/B obligations")


def idle_decisions(rows):
    """Preserve and check real sibling decisions that install no financial instruction."""
    names = []
    for event in rows:
        if event["type"] != "DECISION_ACCEPTED" or "independent_spot_sale" in event["payload"]:
            continue
        p = event["payload"]
        proposal, receipt = p["original_proposal"], p["receipt"]
        name = event["strategy_instance"]
        require(name in ("A", "B") and proposal["strategy_instance"] == name
                and proposal["actions"] == [{"kind": "NO_ORDER"}]
                and p["actions"] == 0 and p["orders"] == [] and "cancellations" not in p
                and "capital_order_owner" not in p and event.get("order_ref") is None
                and receipt["accepted_cursor"] == event["sequence"]
                and receipt["disposition"] == {"disposition": "ACCEPTED", "code": None}
                and receipt["order_refs"] == [] and receipt["decision_key"] == p["decision_key"],
                ("unexpected sibling activity", name, event["sequence"]))
        names.append(dict(strategy=name, sequence=event["sequence"], decision=p["decision_key"]))
    return names


class DisputeCase:
    def __init__(self, case):
        self.case = case
        self.race = case in ("race-buy", "race-cross")
        self.symbol = ETH if case in ("cross-buy", "missing-page") else BTC
        self.symbols = (BTC, ETH) if self.symbol == ETH else (BTC,)
        self.buy = case in ("same-buy", "cross-buy", "same-ioc", "fee-short", "risk-short",
                            "race-buy", "manual-ask", "missing-page")
        self.ioc = case in ("same-ioc", "same-ioc-sell")
        price = "100" if self.buy or case == "equal" else ("99" if case == "worse" else "105")
        self.proposals = [("BUY" if self.buy else "SELL", price, "0.04", "IOC" if self.ioc else "GTC")]
        if case == "fresh-cut":
            self.proposals.append(self.proposals[0])
        if case == "same-multi":
            self.proposals.extend([("SELL", "106", "0.06", "GTC"), ("SELL", "107", "0.01", "GTC")])

    def amount(self, name):
        if name == "C" and self.case in ("same-buy", "fee-short", "risk-short"):
            return "14.01" if self.case == "fee-short" else "14.014"
        return "30"

    def configure(self, svc):
        if self.symbol == BTC:
            svc["domain"]["spot_instruments"] = []
        # Two local unknowns and two additional remote bids can all consume risk.
        if self.case == "race-cross":
            # Both would fit the account and strategy budgets in the absence of crossing.
            svc["limits"].update(max_open_orders=6, max_in_flight_notional="60")
        if self.case in ("same-multi", "manual-bid", "manual-ask"):
            svc["limits"].update(max_open_orders=7, max_in_flight_notional="60")
        if self.case in ("same-buy", "risk-short", "fee-short"):
            svc["risk_contract_version"] = "myrmeon-risk/2"
            svc["limits"].update(confirmed_position_basis="SPOT_REFERENCE",
                                 max_account_position_notional="53" if self.case == "risk-short" else "55")

    def rules(self, name, compare):
        # All Workers may receive every BTC tick. The executable rule itself
        # distinguishes the purchase, the two bids and each later proposal.
        def rule(mark, side, price, qty, tif):
            return dict(id="turn-" + str(mark), when=compare(dict(kind="BEST_BID"), "EQ", str(mark)),
                        action=dict(kind="PLACE_NATIVE", side=side, price=dict(kind="CONST", value=price),
                                    quantity=dict(kind="CONST", value=qty), reduce_only=False,
                                    native_order=dict(order_type="LIMIT", time_in_force=tif)))
        if name in ("A", "B", "opening"):
            return [rule(98, "BUY", "100", "0.1", "GTC")]
        if name == "D" and self.case == "race-cross":
            return [rule(99, "BUY", "105", "0.04", "GTC")]
        start = [rule(97, "BUY", "100", "0.1", "GTC")] if name == "C" else []
        return start + [rule(99 + i, *terms) for i, terms in enumerate(self.proposals)]

    def prepare(self, peer):
        if self.case == "manual-bid":
            peer.manual(BTC, "BUY", "0.01", "105")
        elif self.case == "manual-ask":
            peer.manual(BTC, "SELL", "0.01", "100")
        elif self.case in ("missing-page", "unknown-originals"):
            peer.fault = self.case
        elif self.case == "fresh-cut":
            peer.fault = "stale"
        elif self.case == "late-fill":
            peer.fill(peer.writes[1]["newClientOrderId"], "0.01")
        elif self.case == "same-multi":
            peer.next_partial = "0.01"

    def check_denial(self, tape, summary):
        refused = summary["domains"]["decision_refusals"]
        rejected = summary["domains"]["admission_rejects"]
        case = self.case
        if case == "race-cross":
            require(refused == {"INDEPENDENT_SPOT_CROSSING_ORDER": 1,
                                "INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE": 1} and not rejected,
                    ("missing pending-read veto", refused, rejected))
        elif case in ("missing-page", "unknown-originals", "late-fill"):
            require(refused == {"INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE": 1} and not rejected, refused)
            if case == "missing-page":
                require(any(r["response_status"] == 503 for r in reads(tape, "allOrders", ETH)),
                        "missing ETH page did not reach the native scanner")
            elif case == "late-fill":
                require(any(any(row["status"] == "PARTIALLY_FILLED" and row["executedQty"] == "0.01"
                                for row in e["response"]) for e in reads(tape, "openOrders")),
                        "late fill not in venue response")
            else:
                require(any(e["response"] == [] for e in reads(tape, "openOrders")),
                        "anonymous orders were not omitted")
        elif case == "fee-short" and refused == {"CAPITAL_CONTRACT_SEND_GATE_CLOSED": 1}:
            require(not rejected and not reads(tape, "allOrders"), "unexpected fee prefilter path")
        else:
            require(refused == {"INDEPENDENT_SPOT_PROOF_REJECTED": 1}
                    and sum(rejected.values()) == 1, (refused, rejected))
            require(all(len(reads(tape, path, symbol)) >= 2 for path in ("allOrders", "myTrades")
                        for symbol in self.symbols), "incomplete native history in risk test")
            if case.startswith("manual-"):
                require(any(any(r["clientOrderId"].startswith("manual-") for r in entry["response"])
                            for entry in reads(tape, "openOrders")), "missing manual counterorder")

    def exercise(self, peer, send, status, wait, events, call, baseline, before, svc, digest, restart, folder):
        case = self.case
        start = len(peer.tape)
        began = time.monotonic()
        checks = []
        asset = self.symbol.removesuffix("USDT")
        self.prepare(peer)

        def snapshot(label, expected_writes, fills, active, quantity, cash):
            def settled():
                s = status()
                r = s["responsibilities"]
                other = [o for o in r["orders"] if o["strategy"] not in ("A", "B")]
                current = sorted((o["state"], o["installed_qty"], o["reserved_qty"], o["reserved_cash"])
                                 for o in other)
                require(len(peer.writes) <= expected_writes, ("unexpected placement", label))
                if len(peer.writes) < expected_writes:
                    require(sum(s["domains"]["decision_refusals"].values())
                            <= int(case in ("race-buy", "fresh-cut")), (label, s["domains"]["decision_refusals"]))
                if (len(peer.writes) == expected_writes and s["fills"] == fills
                        and current == sorted(active) and s["seq"] == s["journal_durable"] == len(events())):
                    return s
            s = wait(settled, label, 15)
            r = s["responsibilities"]
            require([o for o in r["orders"] if o["strategy"] in ("A", "B")] == before
                    and r["unknown_count"] == 2 and not r["settlement_pending"]
                    and not r["pending_fills"] and not r["terminal_missing"], ("disputed reserves", label))
            expected = {"USDT": Decimal("20.02") + sum(Decimal(o[3]) for o in active)}
            held = sum(Decimal(o[2]) for o in active)
            if held:
                expected[asset] = held
            require({o["asset"]: Decimal(o["amount"]) for o in r["reserved"]} == expected,
                    ("account reservation", label, r["reserved"]))
            require(r["positions"] == ([dict(asset=asset, quantity=quantity)] if quantity != "0" else []),
                    ("position", label, r["positions"]))
            capital = call(dict(action="STATUS"))["capital"]
            free = {a["strategy_id"]: a["free_cash"] for a in capital["allocations"]}
            require(capital["projection"] == "DURABLE" and free["A"] == free["B"] == "19.99",
                    ("A/B cash", label, free))
            require(sum(Decimal(free[s]) for s in free if s in ("C", "D")) == Decimal(cash),
                    ("liquid cash", label, free, cash))
            if case == "race-cross":
                require(free["C"] == "19.99" and free["D"] == "30", ("competing allocations", free))
            checks.append(dict(step=label, durable=s["journal_durable"], writes=expected_writes, fills=fills,
                               orders=r["orders"], positions=r["positions"], held=r["reserved"], free_cash=free))
            print(label, "verified", flush=True)
            return s

        opening_cash = Decimal(self.amount("C")) - Decimal("10.01")
        if self.race:
            opening_cash += Decimal("30")
        snapshot("original-reserves", 3, 1, [], "0.1", opening_cash)
        send(self.symbol, "proposal", 99)
        if case in DENIALS:
            wait(lambda: sum(status()["domains"]["decision_refusals"].values())
                 >= (2 if case == "race-cross" else 1), "specific denied proposal")
            s = snapshot("denied", 3, 1, [], "0.1", opening_cash)
            self.check_denial(peer.tape[start:], s)
        elif case == "fresh-cut":
            wait(lambda: status()["domains"]["decision_refusals"], "stale account cut refused")
            s = snapshot("stale-denied", 3, 1, [], "0.1", opening_cash)
            require(s["domains"]["decision_refusals"] == {"INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE": 1}
                    and not s["domains"]["admission_rejects"] and any(
                        e["response"]["updateTime"] < peer.updated for e in reads(peer.tape[start:], "account")),
                    "missing stale peer observation")
            interim = events()[len(baseline):]
            require(len(interim) == len(idle_decisions(interim)), "stale cut caused financial activity")
            peer.fault = None
            send(self.symbol, "fresh", 100)
            snapshot("fresh-sale", 4, 1, [("ACKED", "0", "0.04", "0")], "0.1", opening_cash)
        elif self.ioc:
            if self.buy:
                snapshot("partial-ioc-buy-expired", 4, 2, [], "0.12", "17.988")
            else:
                snapshot("partial-ioc-sell-expired", 4, 2, [], "0.08", "22.0879")
        elif self.buy:
            if case == "race-buy":
                wait(lambda: status()["domains"]["decision_refusals"], "second Worker refusal")
            snapshot("one-open-bid", 4, 1, [("ACKED", "0", "0", "4.004")],
                     "0.1", opening_cash - Decimal("4.004"))
        else:
            partial = ("PARTIALLY_FILLED", "0.01", "0.03", "0")
            if case == "same-sell":
                snapshot("open-sale", 4, 1, [("ACKED", "0", "0.04", "0")], "0.1", "19.99")
                peer.fill(peer.writes[3]["newClientOrderId"], "0.01")
            snapshot("partial-sale", 4, 2, [partial], "0.09", "21.03895")
            if case == "same-multi":
                send(self.symbol, "additional", 100)
                active = [partial, ("ACKED", "0", "0.06", "0")]
                snapshot("remaining-inventory", 5, 2, active, "0.09", "21.03895")
                send(self.symbol, "excess", 101)
                wait(lambda: status()["domains"]["decision_refusals"], "insufficient remaining inventory")
                snapshot("excess-denied", 5, 2, active, "0.09", "21.03895")
            peer.fill(peer.writes[3]["newClientOrderId"], "0.03")
            if case == "same-multi":
                snapshot("first-sale-settled", 5, 3, [("ACKED", "0", "0.06", "0")], "0.06", "24.1858")
                peer.fill(peer.writes[4]["newClientOrderId"], "0.06")
                snapshot("both-sales-settled", 5, 4, [], "0", "30.53944")
            else:
                snapshot("sale-settled", 4, 3, [], "0.06", "24.1858")
        time.sleep(.35)
        s = status()
        rows = events()
        require(len(rows) == s["seq"] == s["journal_durable"] == checks[-1]["durable"]
                and rows[:len(baseline)] == baseline and s["fills"] == checks[-1]["fills"]
                and s["responsibilities"]["orders"] == checks[-1]["orders"]
                and len(peer.writes) == checks[-1]["writes"], "unsettled or repeated activity")
        result = self.audit(peer, rows, baseline, checks, s, start, svc, digest)
        if case == "same-sell":
            result["restart"] = check_blocked_restart(restart, folder, rows, events, peer)
        result["seconds"] = round(time.monotonic() - began, 3)
        return result

    def audit(self, peer, rows, baseline, checks, summary, start, svc, digest):
        case = self.case
        new = rows[len(baseline):]
        tape = peer.tape[start:]
        writes = [{k: w[k] for k in ("symbol", "side", "price", "quantity", "timeInForce", "newClientOrderId")}
                  for w in peer.writes]
        require(len({w["newClientOrderId"] for w in writes}) == len(writes), "duplicate wire ID")
        require(all(e["authenticated"] and "controlledHistory" not in e["params"]
                    and "/myrmeon/" not in e["raw_request_line"] for e in peer.tape), "non-native traffic")
        posts = [r for r in peer.tape if r["method"] != "GET"]
        require([r["response_status"] for r in posts] == [200, 503, 503] + [200] * (len(writes)-3)
                and all(r["method"] == "POST" for r in posts), "unexpected native response")
        accepted = [e for e in new if "independent_spot_sale" in e["payload"]]
        installed = [e for e in new if e["type"] == "ORDER_INSTALLED"]
        require(len(accepted) == len(installed) == len(writes) - 3, "proof count")
        proofs = []
        for decision, event, write, terms in zip(accepted, installed, writes[3:], self.proposals):
            proof = decision["payload"]["independent_spot_sale"]
            order = event["payload"]
            require((write["side"], write["price"], write["quantity"], write["timeInForce"]) == terms
                    and write["symbol"] == self.symbol and write["newClientOrderId"] == order["client_order_id"]
                    and (order["side"], order["price"], order["qty"]) == terms[:3]
                    and event["sequence"] == decision["sequence"] + 1
                    and event["strategy_instance"] == decision["strategy_instance"]
                    and proof["head"] == rows[rows.index(decision)-1]["event_id"], "wire/decision mismatch")
            audit_bound_history(proof, svc, order, self.symbols, digest, rows[:rows.index(decision)])
            proofs.append(proof)
        if proofs:
            require(all(len(reads(tape, path, symbol)) >= 2 * len(proofs)
                        for path in ("allOrders", "myTrades") for symbol in self.symbols),
                    "incomplete native pages")
        if case == "same-multi":
            prior, = [r for r in proofs[1]["orders"] if r["clientOrderId"] == writes[3]["newClientOrderId"]]
            require(prior["status"] == "PARTIALLY_FILLED" and prior["executedQty"] == "0.01"
                    and prior["origQty"] == "0.04", "missing partial order in second cut")
        idle = idle_decisions(new)
        expected = [] if self.symbol == ETH else sorted(["A", "B"] * len(self.proposals))
        require(sorted(r["strategy"] for r in idle) == expected, ("missing sibling decisions", idle))
        refusals = summary["domains"]["decision_refusals"]
        if case not in DENIALS:
            require(sum(refusals.values()) == int(case in ("race-buy", "same-multi", "fresh-cut")), refusals)
        else:
            require(len(new) == len(idle), ("denied proposal issued economic events", [r["type"] for r in new]))
        # Match each durable fill to one actual native execution. An anonymous
        # late trade must not enter a strategy's ledger, even with the same size.
        fills = [r["payload"]["report"] for r in rows if r["type"] == "FILL_APPLIED"]
        expected = [(client, t) for client, (_, transactions) in peer.orders.items()
                    if client not in peer.unknown for t in transactions]
        require(len(fills) == len(expected) == summary["fills"], "duplicate or missing ledger fill")
        for client, trade in expected:
            fill, = [f for f in fills if f["native_trade_id"] == str(trade["id"])
                     and f["client_order_id"] == client and f["venue_order_id"] == str(trade["orderId"])]
            require(fill["qty"] == trade["qty"] and fill["price"] == trade["price"]
                    and fill["fee"] == trade["commission"] and fill["fee_asset"] == "USDT"
                    and Decimal(fill["fee"]) == Decimal(trade["quoteQty"]) / 1000, "execution or fee mismatch")
        terminals = [r["payload"] for r in new if r["type"] == "ORDER_TERMINAL"]
        if self.ioc:
            terminal, = terminals
            require(terminal["state"] == "EXPIRED" and terminal["filled_qty"] == "0.02"
                    and terminal["released"] == ("2.002" if self.buy else "0.02"), ("IOC release", terminal))
        duplicate = []
        if case in ("same-sell", "same-multi"):
            client = writes[3]["newClientOrderId"]
            order, executions = peer.orders[client]
            pages = [r["response"] for r in reads(tape, "myTrades", self.symbol)
                     if r["params"].get("orderId") == str(order["orderId"])]
            duplicate = [[t["id"] for t in page] for page in pages]
            require(any(page == executions for page in pages)
                    and (case == "same-multi" or any(page == executions[:1] for page in pages)),
                    ("first execution not observed again", duplicate))
            require(len(terminals) == len(accepted) and all(r["state"] == "FILLED" for r in terminals),
                    "incomplete terminal sale")
        return dict(case=case, tagged=True, native=True, prefix=len(baseline), durable=len(rows),
                    orders=summary["responsibilities"]["orders"], writes=writes, dispositions=refusals,
                    rejections=summary["domains"]["admission_rejects"], events=[r["type"] for r in new],
                    proof_digest=digest(proofs) if proofs else None, proofs=proofs, authenticated_requests=len(peer.tape),
                    checks=checks, fills=fills, terminal=terminals, trade_page_ids=duplicate, limits=svc["limits"],
                    proposals=self.proposals, symbols=self.symbols, idle_decisions=idle,
                    rivals={"C": self.proposals[0], "D": ("BUY", "105" if case == "race-cross" else "100",
                                                         "0.04", "GTC")} if self.race else {},
                    native_reads=[dict(path=e["raw_request_line"].split("?")[0], result=e["response_status"],
                                       symbol=e["params"].get("symbol"), digest=digest(e["response"]))
                                  for e in tape if e["method"] == "GET"])


def check_blocked_restart(restart, folder, rows, events, peer):
    """The tagged writer cannot adopt the next epoch while original IDs are lost."""
    start = len(peer.tape)
    child = restart()
    require(child.wait(35) != 0, "replacement acquired an unresolved writer")
    cut = json.loads((folder / "service-status.recovery.json").read_bytes())
    require(cut["status"] == "BLOCKED" and cut["reason"] == "NATIVE_CLIENT_INVENTORY_UNVERIFIED"
            and cut.get("restore_reason") != "RESTORE_FAILED"
            and not cut["recovery_proof"]["reverse_inventory"] and events() == rows
            and all(e["authenticated"] and e["method"] == "GET" for e in peer.tape[start:])
            and len(peer.writes) == 4, ("unexpected recovery disposition", cut.get("restore_reason")))
    return dict(status=cut["status"], reason=cut["reason"], restore_reason=cut.get("restore_reason"),
                proof=cut["recovery_proof"], read_count=len(peer.tape)-start, posts=0, durable=len(rows))

