"""Independent cash, inventory and hold expectations for the controlled Spot replays."""
from copy import deepcopy
from decimal import Decimal
from hashlib import sha256
import json


def _digest(value):
    data = json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    return sha256(data.encode("utf-8")).hexdigest()


def _money(value):
    return format(value.normalize(), "f")


def expected_resources(seq, count, ack_count, *, deferred=False):
    """A and B stay quarantined at their last open quantities until the settlement cut."""
    assert (count, ack_count) in ((4, 2), (4, 3), (5, 3), (5, 4))
    # Two initial cuts, then one discovery per retained ACK. An unacknowledged
    # native order contributes to the hold, never to the discovery schedule.
    stage = seq - (ack_count + 3)
    if deferred:
        assert (count, ack_count) == (5, 4)
        # Fills at 3, cancellation at 4, fee at 5. Owner proofs at 6..9
        # change attribution only. Settlement at 10 changes the ledger.
        if seq < 10:
            stage = min(seq - 3, 2)
    assert seq >= 1 and stage <= (3 if ack_count >= 3 else -1)
    resting = Decimal("5.25") * (count - 2)  # All bids other than A and B.
    principal = locked = resting
    total = Decimal("10000")
    venue = total
    if stage < 0:
        principal = locked = resting + Decimal("10.5")
    else:
        # The venue debits both trades at once. B's fee appears only after cancellation.
        venue -= Decimal("7.2652") if stage < 2 else Decimal("7.26726")
        if stage == 0:
            locked += Decimal("3.15")
        if stage < 3:
            principal += Decimal("8.4")  # A's 5.25 and B's remaining 3.15.
        else:
            total = venue
    fee = principal * Decimal("0.001")
    held = principal + fee
    # Historical attribution never creates a local working order on this stopped reader.
    return dict(total=_money(total), venue_free=_money(venue - locked), venue_locked=_money(locked),
                local_reserved="0", local_required="0", external_principal=_money(principal),
                external_fee=_money(fee), external_required=_money(held), lock_overlap=_money(locked),
                additional_hold=_money(held - locked), effective_hold=_money(held), usable=None)


def _ledger(funding, fills):
    # Holds belong to the inventory projection. Only SETTLE posts to the cash books.
    strategies = []
    for name, allocation in sorted(funding["books"].items()):
        cash = Decimal(allocation["cash"])
        balances, lots = [], []
        gross = fee = Decimal(0)
        if name in fills:
            trade = fills[name]
            qty = trade["qty"]
            gross = Decimal(qty) * Decimal(trade["price"])
            fee = gross * Decimal("0.001")
            assert not trade.get("commissionPending") and trade["commission"] == _money(fee)
            assert trade["quoteQty"] == _money(gross)
            cash -= gross + fee
            key = dict(schema="myrmeon-native-fill/1", venue="binance", account="synthetic",
                       instrument="BTCUSDT", native_trade_id=str(trade["id"]))
            lots.append(dict(asset="BTC", qty=qty, delivered=qty, cost=_money(gross),
                             entry_fee=_money(fee), at_ns=trade["time"] * 1_000_000, fill_ref=_digest(key)))
            balances.append(dict(asset="BTC", free=qty, reserved="0"))
        balances.append(dict(asset="USDT", free=_money(cash), reserved="0"))
        book = dict(assets=dict(balances=balances), lots=lots, realized_pnl="0", fees_paid=_money(fee),
                    lifetime_bought=_money(gross), lifetime_sold="0")
        strategies.append(dict(strategy=name, book=book))
    return _digest(dict(schema="myrmeon-ledger-state/2", strategies=strategies,
                        unallocated=[dict(asset="USDT", amount="0")], suspense=[]))


def extend(archive, cuts, opens, origins, funding, *, deferred=False):
    """Append three observations and one confirmed batch without changing the retained pins."""
    inputs = archive["cuts"]
    first_fill = len(origins) + 3
    assert len(inputs) == len(cuts) == inputs[-1]["sequence"] == first_fill - 1
    expected = {"A": "800", "B": "400", "desk-tickets": "8800"}
    links = archive["funding"]["body"]["links"]
    if len(links) == 7:
        assert links[6]["body"]["event"]["payload"]["command"]["action"] == "REVOKE"
        assert len(origins) == 4 and origins["late-manual"]["body"]["capital_head"] == links[5]["pin"]
    if len(links) in (6, 7):
        assert links[5]["body"]["event"]["payload"]["command"]["action"] == "ALLOCATE"
        expected.update({"C": "100", "desk-tickets": "8700"})
    assert {name: row["cash"] for name, row in funding["books"].items()} == expected
    assert funding["total"] == "10000" and funding["quote"] == "USDT"
    assert inputs[-1]["ledger"] == _ledger(funding, {})
    claims = inputs[-1]["origins"]
    schedule = ["A", "mixed-manual", "B"]
    if "late-manual" in origins:
        schedule.append("late-manual")
    assert claims == [origins[name] for name in schedule]
    ids = {name: int(record["body"]["ack"]["venue_order_id"]) for name, record in origins.items()}
    assert len(ids) == len(set(ids.values())) == len(schedule)
    assert (len(opens), len(ids)) in ((4, 3), (5, 3), (5, 4))
    # Neither an unacknowledged placement nor its alias can enter the settlement batch.
    assert set(ids.values()) == {row["orderId"] for row in opens[:len(ids)]}
    assert opens == cuts[-1]["opens"] and opens[-1]["orderId"] not in ids.values()
    if deferred:
        assert len(links) == 7 and len(claims) == 4
        # Keep the same opening and all four independently witnessed originals.
        # No original is disclosed to the new owner before trading completes.
        del cuts[2:]
        del inputs[2:]
    base = cuts[-1]["statement"]
    history = deepcopy(base["symbols"]["BTCUSDT"]["allOrders"])
    assert history == [dict(row, time=row["updateTime"], cummulativeQuoteQty="0") for row in opens]
    assert not base["symbols"]["BTCUSDT"]["myTrades"]
    orders = {row["orderId"]: row for row in history}
    at = base["through_ms"] + 1
    if len(links) == 7:
        assert at > cuts[0]["wallet"]["updateTime"] > links[6]["body"]["event"]["payload"]["authority_time_ms"]
    a, b = orders[ids["A"]], orders[ids["B"]]
    a.update(status="FILLED", executedQty="0.05", cummulativeQuoteQty="5.2", updateTime=at)
    b.update(status="PARTIALLY_FILLED", executedQty="0.02", cummulativeQuoteQty="2.06", updateTime=at)
    trade = dict(symbol="BTCUSDT", time=at, commissionAsset="USDT", isBuyer=True)
    fills = {
        "A": dict(trade, orderId=ids["A"], id=9001, price="104", qty="0.05",
                  quoteQty="5.2", commission="0.0052"),
        "B": dict(trade, orderId=ids["B"], id=9002, price="103", qty="0.02",
                  quoteQty="2.06", commission="0", commissionPending=True),
    }
    stages = (0, 1, 2, 2, 2, 2, 2, 3) if deferred else range(4)
    for seq, stage in enumerate(stages, start=len(cuts) + 1):
        now = cuts[-1]["wallet"]["updateTime"] + 1
        if stage == 0:
            assert now == at
        elif stage == 1:
            b.update(status="CANCELED", updateTime=now)
        elif stage == 2:
            fills["B"].update(commissionPending=False, commission="0.00206")

        statement = deepcopy(base)
        statement["through_ms"] = now
        statement["symbols"]["BTCUSDT"] = dict(allOrders=deepcopy(history), myTrades=deepcopy(list(fills.values())))
        live = [{k: v for k, v in row.items() if k not in ("time", "cummulativeQuoteQty")}
                for row in history if row["status"] in ("NEW", "PARTIALLY_FILLED")]
        locked = sum(Decimal(r["price"]) * (Decimal(r["origQty"]) - Decimal(r["executedQty"])) for r in live)
        debit = sum(Decimal(t["quoteQty"]) + Decimal(t["commission"]) for t in fills.values())
        wallet = dict(cuts[-1]["wallet"], updateTime=now, openOrderCount=len(live), balances=[
            dict(asset="USDT", free=_money(Decimal(funding["total"]) - debit - locked), locked=_money(locked)),
            dict(asset="BTC", free="0.07", locked="0"), dict(asset="ETH", free="0", locked="0")])
        # The final observation repeats the complete statement and wallet, changing only cut time.
        settle = stage == 3
        selected = [dict(symbol="BTCUSDT", orderId=ids[name]) for name in ("A", "B")] if settle else []
        visible = claims[:max(0, seq - 5)] if deferred else claims
        inputs.append(dict(sequence=seq, action="SETTLE" if settle else "DISCOVER",
                           orders=selected, origins=deepcopy(visible), ledger=_ledger(funding, fills if settle else {}),
                           wallet=_digest(wallet), opens=_digest(live), history=_digest(statement)))
        cuts.append(dict(wallet=wallet, opens=live, statement=statement))
