"""Read-only PostgreSQL oracle for ordinary shared PAPER IOC purchases."""

from contextlib import closing
from decimal import Decimal
from hashlib import sha256

from paper_first_fee import HOLD, POSTED, fact_from_trade, hold_from_events, verify_history
from paper_pause_witness import _buy_hold, _canonical, _chain, _fee_confirmation, _order_fills, _quote_fee


_OWNERS = ("second-paper", "example-paper")
_TERMS = dict(venue="binance-spot", instrument="BTCUSDT", product="SPOT", side="BUY", qty="1", price="101")
_WRITES = {"ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL"}
_IDENTITY = ("schema", "domain_id", "stream_epoch", "sequence", "type", "payload_digest",
             "order_ref", "attempt_ref", "fill_ref", "financial_revision")


def _digest(value):
    return sha256(_canonical(value)).hexdigest()


def _equal(where, actual, expected):
    if type(actual) is not type(expected) or actual != expected:
        raise AssertionError(f"{where}: expected {expected!r}, got {actual!r}")


def _fields(where, row, **expected):
    for key, value in expected.items():
        if key not in row:
            raise AssertionError(f"{where}: missing {key}, available fields {sorted(row)}")
        _equal(f"{where}.{key}", row[key], value)


def _snapshot(db, through):
    # One statement gives the owner-alive STOP check a single MVCC snapshot.
    # Keep unmatched rows and rows beyond the watermark visible so they fail.
    with closing(db.cursor()) as cur:
        cur.execute("""
            SELECT stream_id, epoch, s.durable_prefix, s.durable_digest,
                   e.sequence, e.event_id, e.event_type, e.logical_run, e.auth_generation,
                   e.financial_revision, e.payload
              FROM myrmeon_journal.journal_streams s
              FULL JOIN myrmeon_journal.journal_events e USING (stream_id, epoch)
             ORDER BY stream_id, epoch, e.sequence
        """)
        rows = cur.fetchall()
    domains = sorted({r[0] for r in rows if r[0].startswith("domain:")})
    _equal(f"domain streams {domains}", len(domains), 1)
    stream = domains[0]
    events, heads = [], {}
    for sid, epoch, end, digest, seq, eid, kind, run, auth, revision, event in rows:
        where = f"{sid} epoch={epoch} sequence={seq} {kind}"
        if sid != stream:
            if seq is not None:
                raise AssertionError(f"{where}: unexpected activity outside {stream}")
            continue
        if end is None or end <= 0:
            raise AssertionError(f"{where}: invalid durable prefix {end}")
        heads[epoch] = (end, digest)
        if seq is None:
            raise AssertionError(f"{where}: no events for durable prefix {end}")
        _equal(where + " absolute sequence", seq, len(events) + 1)
        if seq > end:
            raise AssertionError(f"{where}: beyond durable prefix {end}")
        _fields(where, event, schema="myrmeon-domain-event/2", domain_id=stream[len("domain:"):],
                stream_epoch=epoch, sequence=seq,
                event_id=eid, type=kind, logical_run=run, auth_generation=auth, financial_revision=revision,
                payload_digest=_digest(event["payload"]))
        _equal(where + " event identity", eid, _digest({k: event[k] for k in _IDENTITY}))
        events.append(event)
    _equal("observed epochs", list(heads), list(range(1, through + 1)))
    for epoch, (end, digest) in heads.items():
        last = next(e for e in reversed(events) if e["stream_epoch"] == epoch)
        _equal(f"epoch {epoch} watermark", (end, digest), (last["sequence"], last["event_id"]))
    _equal("logical runs", len({e["logical_run"] for e in events}), 1)
    return stream, [[epoch, mark[0]] for epoch, mark in heads.items()], events


def _decisions(events, batch=False, fee_confirmation=False, *, concurrent=False):
    orders, keys = [], set()
    for e in events:
        kind, epoch, seq = e["type"], e["stream_epoch"], e["sequence"]
        owner = e["strategy_instance"]
        where = f"epoch={epoch} sequence={seq} {owner} {kind}"
        if kind in ("ORDER_SENT", "RESERVATION_RELEASED", "CONFLICT_OBSERVED", "NO_ORDER_RECORDED"):
            raise AssertionError(f"{where}: unexpected in filled PAPER buys")
        if not kind.startswith("DECISION_"):
            continue
        _equal(where + " epoch", epoch, 1)
        _equal(where + " disposition", kind, "DECISION_ACCEPTED")
        if owner not in _OWNERS:
            raise AssertionError(f"{where}: unknown decision owner")
        payload = e["payload"]
        proposal, receipt = payload["original_proposal"], payload["receipt"]
        key = _digest(proposal["decision_key"])
        if key in keys:
            raise AssertionError(f"{where}: repeated decision {key}")
        keys.add(key)
        _fields(where, proposal, strategy_instance=owner, auth_generation=e["auth_generation"],
                logical_run=e["logical_run"])
        _fields(where, proposal["decision_key"], strategy_id=owner, trigger_digest=_digest(proposal["trigger_key"]))
        _fields(where, proposal["trigger_key"], mode="PAPER")
        _fields(where, payload, decision_key=key, payload_digest=proposal["payload_digest"])
        _fields(where, receipt["disposition"], disposition="ACCEPTED")
        refs = receipt["order_refs"]
        _fields(where, receipt, decision_key=key, accepted_cursor=seq + len(refs))
        if payload.get("cancellations"):
            raise AssertionError(f"{where}: unexpected cancellations {payload['cancellations']}")
        if not refs:
            _fields(where, payload, orders=[], actions=0)
            continue
        sizes = (("0.4", "40.4"), ("0.6", "60.6")) if batch and owner == "example-paper" else (("1", "101"),)
        _equal(where + " order count", len(refs), len(sizes))
        ids, actions = [], []
        for index, (ref, (qty, cash)) in enumerate(zip(refs, sizes, strict=True)):
            terms = dict(_TERMS, qty=qty)
            order = _digest(dict(schema="myrmeon-order/1", decision=key, action_index=index,
                                 venue=terms["venue"], instrument=terms["instrument"], side="BUY"))
            ids.append(order)
            actions.append(dict(terms, kind="PLACE_IOC"))
            _fields(f"{where} action={index}", ref, **terms, logical_order_id=order, strategy_instance=owner,
                    mode="PAPER", domain=e["domain_id"], auth_generation=e["auth_generation"],
                    logical_payload_digest=proposal["payload_digest"], reserved_cash=_buy_hold(cash, fee_confirmation),
                    reserved_qty="0")
        _fields(where, payload, orders=ids, actions=len(ids))
        _fields(where, proposal, actions=actions)
        orders.append(e)
    owners = [e["strategy_instance"] for e in orders]
    if concurrent:
        _equal("simultaneous purchase owners", sorted(owners), sorted(_OWNERS))
    else:
        _equal("ordered purchase owners", owners, list(_OWNERS))
    return orders


def _transport(where, proposal, ref, started, sent):
    order = ref["logical_order_id"]
    attempt = _digest(dict(schema="myrmeon-send-attempt/1", order=order,
                           auth_generation=ref["auth_generation"], writer_attempt=0))
    cut = proposal["cut_ref"]
    cut_hash = _digest({k: v for k, v in cut.items() if k != "digest"})
    _fields(where, cut, digest=cut_hash)
    market = _digest(["myrmeon-execution-price/1", ref["venue"], ref["product"], ref["instrument"], cut_hash])
    _fields(where, proposal, dependencies=[market])
    # SimVenue uses a canonical PAPER frame digest, not a signed exchange request.
    frame = {k: ref[k] for k in ("client_order_id", "logical_order_id", "instrument", "side", "price", "qty")}
    frame.update(type="VENUE_ORDER", attempt_id=attempt, execution_market_ref=market)
    writer = started["payload"]["writer_id"]
    if not writer.strip():
        raise AssertionError(f"{where}: empty writer identity")
    for e, kind, wire in ((started, "WRITER_STARTED", sha256(b"writer-start").hexdigest()),
                          (sent, "HANDED_OFF", _digest(frame))):
        _fields(where + " " + kind, e, attempt_ref=attempt)
        _fields(where + " " + kind, e["payload"], schema="myrmeon-transport-fact/1", writer_id=writer,
                logical_order_id=order, attempt_id=attempt, kind=kind, wire_digest=wire)
    _equal(where + " writer sequence", sent["payload"]["writer_sequence"], started["payload"]["writer_sequence"] + 1)


def _purchase(decision, trades, group, settled, index=0, fee_confirmation=False, first_fee=False, *, placed=1):
    payload = decision["payload"]
    ref = payload["receipt"]["order_refs"][index]
    owner, order = decision["strategy_instance"], ref["logical_order_id"]
    where = f"{owner} order={order} client={ref['client_order_id']}"
    trade = trades[-1]
    qty = ref["qty"]
    cash = str(Decimal(qty) * 101)
    if len(trades) == 2:
        _fields(where + " partial order", ref, qty="0.4", reserved_cash=_buy_hold("40.4", fee_confirmation))
        qty, cash = "0.2", "20.2"
    for item in trades:
        _fields(where + " tape", item, liquidity_model="myrmeon-sim-continuous-depth/1", instrument="BTCUSDT",
                client_order_id=ref["client_order_id"], side="BUY", qty=qty, price="101",
                gross_quote=cash, fee_asset="USDT", fee=_quote_fee(cash, fee_confirmation))
    expected = [(placed, "ORDER_INSTALLED"), (placed, "TRANSPORT_INSTALLED"), (placed, "TRANSPORT_INSTALLED"),
                (placed, "ORDER_ACKNOWLEDGED")]
    if settled is not None:
        expected.extend([(settled, "FILL_APPLIED")] * len(trades) + [(settled, "ORDER_TERMINAL")])
    _equal(where + " postings", [(e["stream_epoch"], e["type"]) for e in group], expected)
    for e in group:
        _fields(f"{where} sequence={e['sequence']}", e, strategy_instance=owner, order_ref=order,
                auth_generation=ref["auth_generation"])
    install, started, sent, ack = group[:4]
    _equal(where + " installation sequence", install["sequence"], decision["sequence"] + 1 + index)
    _fields(where + " installation", install["payload"], order_id=order, strategy=owner,
            decision_key=payload["decision_key"], venue=ref["venue"], product="SPOT", instrument=ref["instrument"],
            **{k: ref[k] for k in ("client_order_id", "side", "qty", "price", "reserved_cash",
                                   "reserved_qty", "auth_generation")})
    _transport(where, payload["original_proposal"], ref, started, sent)
    _fields(where + " ACK", ack["payload"], state="ACKED", venue_order_id=trade["venue_order_id"])
    accepted = ack["payload"]["report"]
    scope = dict(venue=ref["venue"], account=accepted["account"], instrument=ref["instrument"],
                 client_order_id=trade["client_order_id"], venue_order_id=trade["venue_order_id"])
    _fields(where + " ACK report", accepted, **scope, kind="ACCEPTED", provenance="sim-venue")
    if settled is None:
        return
    terminal = group[-1]
    for ordinal, (fill, item) in enumerate(zip(group[4:-1], trades, strict=True), 1):
        kind = "FILLED" if settled == placed and ordinal == len(trades) else "PARTIALLY_FILLED"
        source = "sim-venue" if settled == placed else "recovery-observed"
        if first_fee and item["native_trade_id"] == "binance-spott3":
            item = dict(item, fee="0")
        _posting(where, scope, fill, item, kind, source)
    if fee_confirmation:
        _fields(where + " terminal", terminal["payload"], released="0")
    report = group[-2]["payload"]["report"]
    _fields(where + " terminal", terminal["payload"], state="FILLED", filled_qty=ref["qty"], product="SPOT", report=report)


def _posting(where, scope, fill, trade, kind, source):
    # Tape recovery installs a partial observation. The full quantity independently
    # closes this non-budget order, retaining that same raw report on the terminal.
    report = fill["payload"]["report"]
    _fields(where + " raw report", report, **scope, kind=kind, provenance=source,
            time=dict(timeline=fill["logical_time"]["timeline"], ticks_ns=trade["at_ns"]),
            **{k: trade[k] for k in ("native_trade_id", "qty", "price", "gross_quote", "fee", "fee_asset")})
    fill_id = _digest(dict(schema="myrmeon-native-fill/1", venue=scope["venue"], account=scope["account"],
                           instrument=scope["instrument"], native_trade_id=trade["native_trade_id"]))
    _fields(where, fill, fill_ref=fill_id)
    _fields(where + " fill", fill["payload"], fill_ref=fill_id, kind=kind, product="SPOT",
            **{k: trade[k] for k in ("client_order_id", "native_trade_id", "qty", "price", "fee")})
    _fields(where + " settlement", fill["payload"]["settlement"], cost_basis=trade["gross_quote"],
            fee=trade["fee"], realized_pnl="0")
    if trade["fee"] != "0":
        _fields(where + " entry", fill["payload"]["settlement"], realized_entry_fee="0", released_reservation="0")


def _check_fee_observations(events, trades, account, through):
    """One late confirmation and no new debit, including on a second restore."""
    _equal("native fee tape IDs", [t["native_trade_id"] for group in trades for t in group],
           [f"binance-spott{i}" for i in range(1, 5)])
    fee = _fee_confirmation(trades[1][-1])
    rows = [e for e in events if e["payload"].get("disposition") in ("ACCOUNT_SETTLEMENT", "ACCOUNT_DIFFERENCES")]
    expected = [(2, "ACCOUNT_SETTLEMENT")] if through >= 2 else []
    expected.extend((epoch, "ACCOUNT_DIFFERENCES") for epoch in range(2, through + 1))
    _equal("ordered account confirmations", [(e["stream_epoch"], e["payload"]["disposition"]) for e in rows], expected)
    previous = max(t["at_ns"] for group in trades for t in group)
    for row in rows:
        _fields("account observation", row, type="RECOVERY_OBSERVED", order_ref=None, fill_ref=None)
    for row in rows[1:]:
        payload = row["payload"]
        witness = payload["witness"]
        cutoff = witness["cutoff_ns"]
        if type(cutoff) is not int or cutoff <= previous:
            raise AssertionError("Stale fee witness")
        if row["stream_epoch"] == 2:
            _fields("late fee confirmation", rows[0]["payload"], account=account, settlement=fee, cutoff_ns=cutoff)
        _fields("fee reconciliation", payload, differences=[])
        _fields("fee witness", witness, schema="myrmeon-account-witness/1", venue="binance-spot", account=account,
                product="SPOT", coverage=dict(from_ns=0, through_ns=cutoff, complete=True), settlements=[fee, fee],
                positions=[], balances=[dict(asset="BTC", free="2", locked="0"),
                                        dict(asset="USDT", free="297.798", locked="0")])
        previous = cutoff


def inspect_prefix(db, tape: bytes, *, settled_epoch: int | None, through_epoch: int, batch=False,
                   split=False, partial=False, fee_confirmation=False, interleaved=False, first_fee=None):
    """Check the purchase prefix before the resumed sale, including every target ACK."""
    if type(through_epoch) is not int or through_epoch < 1 or (
            settled_epoch is not None and (type(settled_epoch) is not int or settled_epoch not in (1, 2)
                                           or settled_epoch > through_epoch)):
        raise ValueError(f"Invalid settlement epoch {settled_epoch!r} through {through_epoch!r}")
    if not tape.endswith(b"\n"):
        raise AssertionError("Incomplete SimVenue trade tape")
    if interleaved and (not (batch and partial and fee_confirmation) or split or settled_epoch == 2):
        raise ValueError("Interleaved delivery requires the original fee-bearing partial batch")
    batch = batch or split
    if fee_confirmation and not partial:
        raise ValueError("Fee confirmation requires a partial fill")
    if partial and (not batch or settled_epoch == 2):
        raise ValueError("Partial fills require the original batch owner")
    count = 3 if batch else 2
    trades = [[trade for trade, _ in group] for group in _order_fills(list(_chain(tape)), count, partial)]
    stream, marks, events = _snapshot(db, through_epoch)
    holds = [e for e in events if HOLD in e["payload"]]
    if first_fee is None:
        first_fee = bool(holds)
    if first_fee and not interleaved:
        raise ValueError("First charge requires the interleaved fee batch")
    _equal("pending quote fee anchors", len(holds), int(first_fee and settled_epoch == 1))
    _equal("pending quote fee details", [e for e in events if
           "fee_status" in e["payload"].get("settlement", {})], holds)
    posts = [e for e in events if e["payload"].get("disposition") == POSTED]
    _equal("first quote fee debit count", len(posts), int(first_fee and through_epoch >= 2))
    decisions = _decisions(events, batch, fee_confirmation)
    writes = [e for e in events if e["type"] in _WRITES]
    purchases = [(d, index, order) for d in decisions for index, order in enumerate(d["payload"]["orders"])]
    ids = [order for _, _, order in purchases]
    _equal("distinct logical orders", len(set(ids)), count)
    _equal("posting order references", {e["order_ref"] for e in writes}, set(ids))
    groups = [[e for e in writes if e["order_ref"] == order] for order in ids]
    epochs = [settled_epoch if interleaved else 1] + [settled_epoch] * (count - 1)
    if split and settled_epoch is not None:
        # Original delivery settles only the first target. Tape replay settles the second.
        epochs[1:] = [1, 2 if settled_epoch == 2 else None]
    for (decision, index, _), trade, group, epoch in zip(purchases, trades, groups, epochs, strict=True):
        _purchase(decision, trade, group, epoch, index, fee_confirmation, first_fee)
    if first_fee:
        _equal("native fee tape IDs", [t["native_trade_id"] for group in trades for t in group],
               [f"binance-spott{i}" for i in range(1, 5)])
        if holds:
            t3 = trades[1][-1]
            fact = fact_from_trade(hold_from_events(events, t3), t3)
            if through_epoch >= 2:
                verify_history(events, fact, events[-1]["payload"]["witness"], through_epoch)
        if through_epoch == 1:
            _equal("no early account observation", [e for e in events if e["type"] == "RECOVERY_OBSERVED"], [])
    elif fee_confirmation:
        _check_fee_observations(events, trades, groups[0][3]["payload"]["report"]["account"], through_epoch)
    if batch and settled_epoch is not None:
        if max(g[3]["sequence"] for g in groups[1:]) >= min(g[4]["sequence"] for g in groups[1:] if len(g) > 4):
            raise AssertionError("Both target ACKs must precede either target fill")
    if partial:
        expected_suffix = [(order, e["type"]) for order, group in zip(ids[1:], groups[1:], strict=True)
                           for e in group[4:]]
        _equal("ordered target executions", [(e["order_ref"], e["type"]) for e in writes
               if e["order_ref"] in ids[1:] and e["type"] in ("FILL_APPLIED", "ORDER_TERMINAL")],
               expected_suffix)
    if interleaved:
        if groups[0][3]["sequence"] >= decisions[1]["sequence"]:
            raise AssertionError("The stopped sibling ACK must precede target admission")
        if settled_epoch is not None:
            # Venue tape order stays t1,t2,t3,t4. Only the delivery sequence changes.
            sibling, first, second = groups
            ordered = [first[4], sibling[4], sibling[5], first[5], first[6], second[4], second[5]]
            start = first[4]["sequence"] - 1
            _equal("interleaved seven-event suffix", events[start:start + len(ordered)], ordered)
            _equal("interleaved native postings", [row["payload"]["native_trade_id"] for row in ordered
                   if row["type"] == "FILL_APPLIED"], [f"binance-spott{i}" for i in (2, 1, 3, 4)])
    elif groups[0][-1]["sequence"] >= decisions[1]["sequence"]:
        raise AssertionError("Sibling terminal must precede the target purchase decision")
    observations = [e for e in events if e["type"] == "RECOVERY_OBSERVED"
                    and e["payload"].get("source") == "venue-account-trade-tape"]
    expected = [(2, order) for order, epoch in zip(ids, epochs, strict=True) if epoch == 2]
    _equal("recovered tape postings", sorted((e["stream_epoch"], e["order_ref"]) for e in observations),
           sorted(expected))
    by_order = {e["order_ref"]: e for e in observations}
    for order, order_trades, group in zip(ids[1:], trades[1:], groups[1:], strict=True):
        _equal("shared SimVenue account", group[3]["payload"]["report"]["account"],
               groups[0][3]["payload"]["report"]["account"])
        if order in by_order:
            trade, = order_trades
            recovered = by_order[order]
            _fields("recovery observation", recovered, fill_ref=group[4]["fill_ref"])
            _fields("recovery observation payload", recovered["payload"], native_trade_id=trade["native_trade_id"],
                    occurrence_ns=trade["at_ns"], price="101", qty=trade["qty"])
    if batch:
        result = dict(stream=stream, marks=marks, targets=[t[0]["client_order_id"] for t in trades[1:]],
                      orders=ids[1:], events=events)
        if interleaved:
            result.update(sibling_order=ids[0], sibling_target=trades[0][0]["client_order_id"])
        return result
    return dict(stream=stream, marks=marks, target=trades[1][0]["client_order_id"], order=ids[1], events=events)
