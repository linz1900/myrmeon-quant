"""Match uninterrupted and recovered managed PAPER behavior across two fresh lanes.

The account, sessions, times, event identifiers and absolute cursors are scoped to
each installation. Verify them against the installation before comparing behavior.
"""
from decimal import Decimal
from hashlib import sha256

from check_prepared_paper_once import until
from check_strategy_paper import cli, read
from paper_inflight_journal import _transport
from paper_pause_witness import _canonical, _chain, _settled_trades
from paper_paused_fills import _engine, _memory, interleaved_callback
from paper_resume_probe import decision_book, economic_decision


def _fields(row, *keys):
    return {k: row[k] for k in keys}


def reference_schema(builtin, idle_first, first_fee=False):
    profile = ("snapshot-" if builtin else "") + ("idle-" if idle_first else "")
    return "myrmeon-paper-" + profile + ("first-fee-" if first_fee else "") + "reference/1"


def _first_charge(lane, events, facts, trade, epoch):
    from paper_first_fee import enabled, fact_from_trade, hold_from_events, read_fact, verify_history

    assert enabled(lane)
    hold = hold_from_events(events, trade)
    fact = fact_from_trade(hold, trade)
    assert fact == read_fact(lane, trade)
    statement = facts[-1]["payload"]["witness"]
    verify_history(events, fact, statement, epoch)
    if epoch == 1:
        assert (lane / "fixture-first-statement.json").read_bytes() == _canonical(statement)
    return facts[0]


def verify_reference(lane, events, checkpoint, *, expected=None, rust_process=False, builtin=False, idle_first=False,
                     first_fee=False):
    """Compare the first sale at 100.5 with a separate uninterrupted installation."""
    replay = expected is not None
    owner = "example-paper"
    resume = checkpoint["resume"]
    assert checkpoint["strategy_instance"] == owner and resume["clean_close"]
    assert resume["service_epoch"] == (3 if replay else 1)
    assert resume["auth_generation"] == (2 if replay else 1)
    assert not resume["pending_decisions"]
    assert [e["sequence"] for e in events] == list(range(1, len(events) + 1))
    assert {e["stream_epoch"] for e in events} == ({1, 2, 3} if replay else {1})
    facts = [e for e in events if e["type"] == "RECOVERY_OBSERVED"]
    assert (lane / "fixture-first-fee").is_file() == first_fee
    if not first_fee:
        assert [e["payload"]["disposition"] for e in facts] == (
            ["ACCOUNT_SETTLEMENT", "ACCOUNT_DIFFERENCES", "ACCOUNT_DIFFERENCES"] if replay else [])
    assert all(e["type"] != "DECISION_REJECTED" for e in events)
    assert not (builtin and rust_process)
    if builtin:
        from paper_snapshot import inspect_builtin

        assert "paused_observer" not in checkpoint and "callback_memory" not in _engine(checkpoint)
        snapshot = inspect_builtin(checkpoint, "idle-flat" if idle_first else "flat")
        callback = None
    else:
        strategy = dict(strategy_id=owner, program_digest=resume["program_digest"])
        memory = _engine(checkpoint)["callback_memory"]
        assert memory == _memory(strategy, events)
        observed = checkpoint["paused_observer"]
        assert observed["coverage_policy"] == "myrmeon-paper-sibling/1"
        assert observed["strategy"] == owner and observed["program_digest"] == strategy["program_digest"]
        assert observed["manifest_digest"] == checkpoint["manifest_digest"]
        assert ("observation" in observed) == replay
        assert observed["callback"] == interleaved_callback(rust_process)
        pin = observed["callback"]["source_sha256"]
        suffix = ".exe" if rust_process else ".py"
        staged = lane.parent / "profile" / "strategies" / (pin + suffix)
        assert sha256(staged.read_bytes()).hexdigest() == pin
        callback = observed["callback"]
    assert checkpoint["account"]["cash_free"] == "299.2985"
    assert all(checkpoint["account"][k] == "0" for k in ("base_free", "position", "projected_position"))

    venue = read(lane / "venue.json")
    scope = _fields(venue, "venue", "account", "instrument", "product")
    tape = (lane / "venue-tape.jsonl").read_bytes()
    trades = _settled_trades(tape, (lane / "venue-tape.jsonl.market-journal").read_bytes(),
                             scope, venue["timeline"], 3, True, partial=True, fee_confirmation=True)
    assert len(trades) == len(list(_chain(tape))) == 5
    by_trade = {trade["native_trade_id"]: trade for trade in trades}
    charge = _first_charge(lane, events, facts, trades[2], resume["service_epoch"]) if first_fee else None
    posted = [e for e in events if e["type"] in ("FILL_APPLIED", "ORDER_TERMINAL")]
    assert [e["type"] for e in posted] == ["FILL_APPLIED"] + ["FILL_APPLIED", "ORDER_TERMINAL"] * 4
    assert [e["strategy_instance"] for e in posted] == [owner, "second-paper", "second-paper"] + [owner] * 6
    assert [e["sequence"] for e in posted[:7]] == list(range(posted[0]["sequence"], posted[0]["sequence"] + 7))
    assert [e["payload"]["report"]["native_trade_id"] for e in posted] == [
        f"binance-spott{n}" for n in (2, 1, 1, 3, 3, 4, 4, 5, 5)]
    assert len({e["order_ref"] for e in posted}) == 4
    assert len({e["fill_ref"] for e in posted if e["type"] == "FILL_APPLIED"}) == 5
    assert posted[0]["order_ref"] == posted[3]["order_ref"]
    costs = {owner: Decimal(300), "second-paper": Decimal(200)}
    balances = {k: Decimal(0) for k in costs}
    effects = []
    # Reconstruct total cash (free plus held) using the original reports and
    # the one separate charge. The venue tape includes the fee on t3 already.
    for event in events:
        payload = event["payload"]
        who = event["strategy_instance"]
        if event is charge:
            assert who == owner and balances[who] == 1 and costs[who] == Decimal("198.9192")
            costs[who] -= Decimal(payload["consumed"])
            assert costs[who] == Decimal("198.899")
            fact = payload["fact"]
            hold = fact["hold"]
            effects.append(dict(owner=who, kind=payload["disposition"], trade=hold["native_trade_id"],
                                asset=hold["asset"], reserved=hold["reserved"], consumed=payload["consumed"],
                                released=payload["released"], cash=str(costs[who]), position=str(balances[who])))
            continue
        if event["type"] not in ("FILL_APPLIED", "ORDER_TERMINAL"):
            continue
        report = payload["report"]
        trade = by_trade[report["native_trade_id"]]
        assert report["account"] == scope["account"] and report["time"]["ticks_ns"] == trade["at_ns"]
        assert all(report[k] == trade[k] for k in (
            "venue_order_id", "client_order_id", "instrument", "price", "qty", "gross_quote", "fee_asset"))
        pending = first_fee and trade["native_trade_id"] == "binance-spott3"
        assert report["fee"] == ("0" if pending else trade["fee"])
        effect = dict(owner=who, kind=event["type"], trade=trade["native_trade_id"])
        if event["type"] == "FILL_APPLIED":
            buying = trade["side"] == "BUY"
            signed = 1 if buying else -1
            costs[who] -= signed * Decimal(trade["gross_quote"]) + Decimal(report["fee"])
            balances[who] += signed * Decimal(trade["qty"])
            settlement = dict(cost_basis=trade["gross_quote"] if buying else "101",
                              realized_pnl="0" if buying else "-0.6005", realized_entry_fee="0" if buying else "0.101",
                              fee=report["fee"], released_reservation="0")
            if pending:
                settlement["fee_status"] = "PENDING_QUOTE_V1"
            assert payload["settlement"] == settlement
            effect.update(settlement=payload["settlement"], position=str(balances[who]), cash=str(costs[who]))
        else:
            prior = events[event["sequence"] - 2]
            assert prior["type"] == "FILL_APPLIED" and prior["order_ref"] == event["order_ref"]
            assert prior["payload"]["report"] == report
            assert payload["state"] == "FILLED" and payload["released"] == "0"
            effect.update(cumulative=payload["filled_qty"])
        effects.append(effect)
    assert costs == {owner: Decimal("299.2985"), "second-paper": Decimal("98.899")}
    assert balances == {owner: 0, "second-paper": 1}

    decisions = [e for e in events if e["type"] == "DECISION_ACCEPTED"]
    placements = [e for e in decisions if e["payload"]["receipt"]["order_refs"]]
    assert [e["strategy_instance"] for e in placements] == ["second-paper", owner, owner]
    orders = []
    for decision in placements:
        payload = decision["payload"]
        proposal, receipt = payload["original_proposal"], payload["receipt"]
        assert cli["_desk_digest"](proposal["decision_key"]) == payload["decision_key"] == receipt["decision_key"]
        assert receipt["accepted_cursor"] == decision["sequence"] + len(receipt["order_refs"])
        for action, ref in zip(proposal["actions"], receipt["order_refs"], strict=True):
            assert action == dict(kind="PLACE_IOC", **_fields(ref, "venue", "product", "instrument", "side", "price", "qty"))
            assert ref["strategy_instance"] == decision["strategy_instance"] == proposal["strategy_instance"]
            writes = [e for e in events if e["order_ref"] == ref["logical_order_id"] and e is not charge]
            assert [e["type"] for e in writes[:4]] == [
                "ORDER_INSTALLED", "TRANSPORT_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_ACKNOWLEDGED"]
            assert [e["type"] for e in writes[4:]] == ["FILL_APPLIED"] * (2 if ref["qty"] == "0.4" else 1) + ["ORDER_TERMINAL"]
            _transport("managed reference", proposal, ref, writes[1], writes[2])
            assert all(e["strategy_instance"] == ref["strategy_instance"] for e in writes)
            assert all(e["payload"]["report"]["client_order_id"] == ref["client_order_id"] for e in writes[3:])
            orders.append(_fields(ref, "strategy_instance", "qty", "price", "side", "reserved_qty", "reserved_cash"))
    assert [(r["qty"], r["reserved_qty"], r["reserved_cash"]) for r in orders] == [
        ("1", "0", "101.101"), ("0.4", "0", "40.4404"), ("0.6", "0", "60.6606"), ("1", "1", "0")]
    tail = [e for e in decisions if e["sequence"] > posted[6]["sequence"]]
    first = posted[6]["sequence"] + 1 + len(facts)
    checks = []
    if idle_first:
        wait, sale, idle = tail
        assert wait["sequence"] == first and wait["order_ref"] is None
        checks.append((wait, 4, "100", "49"))
    else:
        sale, idle = tail
    assert sale == placements[-1] and idle == events[-1] and sale["sequence"] == first + int(idle_first)
    assert idle["sequence"] == posted[-1]["sequence"] + 1
    assert idle["sequence"] == checkpoint["accepted_cursor"] == resume["accepted_cursor"]
    assert idle["payload"]["receipt"]["decision_key"] == resume["last_decision_key"]
    assert resume["receipt_digest"] == cli["_desk_digest"](dict(
        schema="myrmeon-worker-receipt-identity/1", last_decision_key=resume["last_decision_key"],
        accepted_cursor=resume["accepted_cursor"], receipts=[]))
    signals = []
    checks.extend(((sale, 4, "100.5", "50"), (idle, 5, "100.5", "51")))
    for decision, count, bid, qty in checks:
        proposal = decision["payload"]["original_proposal"]
        assert decision["strategy_instance"] == owner and proposal["auth_generation"] == resume["auth_generation"]
        prior = events[decision["sequence"] - 2]["financial_revision"]
        receipt = decision["payload"]["receipt"]
        assert proposal["decision_key"]["predecessor_revision"] == proposal["predecessor_revision"] == prior, (
            proposal["predecessor_revision"], prior)
        assert receipt["economic_revision"] == prior + 1
        assert receipt["decision_key"] == cli["_desk_digest"](proposal["decision_key"])
        assert proposal["decision_key"]["trigger_digest"] == cli["_desk_digest"](proposal["trigger_key"])
        book = decision_book(lane, proposal, until, trade_prefix=count)
        if decision is not sale:
            economic_decision(decision["payload"], owner, resume["auth_generation"], prior, decision["sequence"])
        assert book["bids"][0] == dict(price=bid, qty=qty)
        assert book["asks"][0] == dict(price="101", qty="50")
        signals.append(dict(book=book, actions=proposal["actions"]))
    assert signals[-2]["actions"][0]["side"] == "SELL" and signals[-1]["actions"] == [dict(kind="NO_ORDER")]
    assert sale["payload"]["original_proposal"]["position_guard"] == dict(instrument="BTCUSDT", projected="1")
    visible = []
    if not builtin:
        for item in memory["state"].split(","):
            kind, epoch, sequence, *refs = item.split(":")
            event = events[int(sequence) - 1]
            assert event["type"] == kind and event["strategy_instance"] == owner
            assert event["stream_epoch"] == int(epoch)
            assert refs == ([event["fill_ref"]] if kind == "FILL_APPLIED" else [])
            visible.append(dict(kind=kind, trade=event["payload"]["report"]["native_trade_id"]))
        assert visible == [dict(kind=e["type"], trade=e["payload"]["report"]["native_trade_id"])
                           for e in posted if e["strategy_instance"] == owner]
    schema = reference_schema(builtin, idle_first, first_fee)
    result = dict(schema=schema, manifest=checkpoint["manifest_digest"],
                  program=resume["program_digest"], callback=callback, orders=orders,
                  visible=visible, domain=effects, signals=signals,
                  account=_fields(checkpoint["account"], "cash_free", "base_free", "position", "projected_position"))
    if builtin:
        from paper_snapshot import initial_decisions
        result["snapshot"] = snapshot
        result["opening"] = initial_decisions(lane, events[:posted[0]["sequence"] - 1])
    if replay:
        assert _canonical(result) == _canonical(expected), [k for k in result if result[k] != expected.get(k)]
    print("PASS", "resumed equals uninterrupted" if replay else "uninterrupted reference",
          cli["_desk_digest"](result), "builtin snapshot" if builtin else f"callback sequence {memory['sequence']}",
          "accepted", resume["accepted_cursor"],
          "input", resume["input_cursor"], "four orders, five trades, one SELL and NO_ORDER", flush=True)
    return result
