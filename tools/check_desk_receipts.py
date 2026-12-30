"""Verify original Spot placement receipts across termination or a lost final response."""
from contextlib import closing
import json
from pathlib import Path

from check_desk_parallel import _fields, assert_post, audit_journal, signed_fields
from check_supervised_execution import cli, stop_test_supervisor
from check_desk_settlement import closed_journal
from check_supervised_retirement import wait_for


def live_prefix(db, stream):
    with closing(db.cursor()) as cursor:
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                          WHERE stream_id=%s ORDER BY epoch, sequence""", (stream,))
        return [row for (row,) in cursor.fetchall()]


def interrupt_last(svc, peer, proc, db, stream):
    """The peer has booked B but has not sent even the HTTP headers."""
    assert peer.blocked.wait(10), "missing third placement"
    try:
        # Join the signed client ID to B's local intent for the test oracle.
        # Neither that intent nor its mapping enters the replacement database.
        def installations():
            return [e for e in live_prefix(db, stream) if e["type"] == "ORDER_INSTALLED"]
        installed = wait_for(installations, lambda rows: len(rows) >= 3, seconds=3)
        assert installed[0]["payload"]["personal_book"] == "desk-tickets"
        assert [e["strategy_instance"] for e in installed[1:]] == ["A", "B"]
        assert len({e["order_ref"] for e in installed}) == 3
        assert proc.poll() is None and not peer.released.is_set()
        from spot_archive_custody import retain_desk
        directory = Path(svc["status_file"]).with_suffix(".placements")
        peer.interrupted_capital = capital_links(directory, live_prefix(db, stream), 5)
        peer.interrupted_witness = retain_desk(peer.custody_dir / "lost-b.json", db, stream,
                                               peer.early_records, peer.interrupted_capital)
        assert proc.poll() is None and not peer.released.is_set()
        stop_test_supervisor(proc)
        assert proc.poll() is not None and not peer.timed_out
    finally:
        peer.released.set()
    assert peer.finished.wait(5) and not peer.timed_out
    folder = Path(svc["status_file"]).with_suffix(".placements")
    after = {p.stem: p.read_bytes() for p in folder.glob("*.json")}
    assert after == peer.early_records and not list(folder.glob("*.pending"))
    return audit_blocked_posts(peer, installed)


def audit_blocked_posts(peer, installed):
    """The last signed POST is peer evidence only. Its response never left the handler."""
    count = peer.block_at
    with peer.lock:
        posts = [e for e in peer.tape if e["method"] != "GET"]
        assert len(posts) == len(peer.orders) == count and not peer.cancelled.is_set()
        clients = [e["payload"]["client_order_id"] for e in installed]
        assert len(set(clients)) == count and clients == [post["params"]["newClientOrderId"] for post in posts]
        assert clients == list(peer.orders) and set(clients) == peer.submitted
        for post, (client, (native, fills)) in zip(posts, peer.orders.items(), strict=True):
            assert post["authenticated"] and post["tls"] and post["response_status"] == 200
            signed_fields(post)
            assert_post(post, client, "105", "0.05")
            assert not fills and native["status"] == "NEW"
            assert post["response"]["orderId"] == native["orderId"]
        assert len({p["response"]["orderId"] for p in posts}) == count
    return posts


def interrupted_prefix(svc, peer, proc, db):
    stream = "domain:" + svc["domain"]["domain_id"]
    posts = interrupt_last(svc, peer, proc, db, stream)
    events, marks = closed_journal(db, stream)
    assert [m[0] for m in marks] == [1]
    peer.early_witness.compare_closed(events, final=False)
    peer.interrupted_witness = peer.interrupted_witness.compare_closed(events, final=True)
    directory = Path(svc["status_file"]).with_suffix(".placements")
    assert peer.interrupted_capital == capital_links(directory, events, 5)
    assert peer.interrupted_capital[:4] == peer.early_capital
    assert not any(e["type"] in ("FILL_APPLIED", "ORDER_TERMINAL") for e in events)
    acks = [e for e in events if e["type"] == "ORDER_ACKNOWLEDGED"]
    assert [e["strategy_instance"] for e in acks] == ["desk-tickets", "A"]
    assert {e["order_ref"] for e in acks} == set(peer.early_records) - {"opening"}
    for e, post in zip(acks, posts[:2], strict=True):
        entry = json.loads(peer.early_records[e["order_ref"]], object_pairs_hook=_unique)
        assert entry["pin"] == cli["_desk_digest"](entry["body"])
        assert entry["body"]["owner"]["book"] == e["strategy_instance"]
        assert entry["body"]["ack"] == e["payload"]["report"]
        assert entry["body"]["ack"]["venue_order_id"] == str(post["response"]["orderId"])
    print("PASS B client ID matched to third signed GTC before response, original process terminated, "
          "2 ACKs in Journal, 2 original placement receipts, zero fills", flush=True)


def _owner(rows, name, placed, commands, grant, request_id):
    if name == "desk-tickets":
        request, = [e["payload"] for e in rows if e["type"] == "PERSONAL_REQUEST_CHANGED"
                    and e["payload"]["request"] == "ADMITTED"
                    and e["payload"]["terms"]["request_id"] == request_id]
        assert request["approved"]["logical_order_id"] == placed["order_ref"]
        assert request["terms"]["request_id"] == placed["payload"]["request_id"] == request_id
        assert request["terms_sha256"] == cli["_desk_digest"](request["terms"])
        return dict(kind="PERSONAL", book=name, request=request["terms"], request_id=request_id,
                    request_digest=request["terms_sha256"])
    decision = rows[placed["sequence"] - 2]["payload"]
    contract = commands[name]["contract"]
    binding = {k: contract[k] for k in ("strategy_id", "allocation_id", "contract_id", "generation", "execution_id")}
    binding.update(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"])
    return dict(kind="STRATEGY", book=name, task_id="trend", owner=binding,
                decision=decision["decision_key"], proposal_digest=decision["payload_digest"],
                proposal=decision["original_proposal"])


def _unique(pairs):
    obj = dict(pairs)
    assert len(obj) == len(pairs), "duplicate receipt field"
    return obj


def capital_links(directory, rows, count, *, late_allocation=False, revoked=False):
    """Compare the writer's retained links to the independent original PostgreSQL prefix."""
    events = [e for e in rows if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"]
    files = sorted((directory / "capital").glob("*.json"))
    assert len(events) == len(files) == count
    links = []
    head = "0" * 64
    for path, event in zip(files, events, strict=True):
        assert path.stem == f'{event["sequence"]:020d}' and not path.is_symlink()
        entry = json.loads(path.read_bytes(), object_pairs_hook=_unique)
        command = event["payload"]["command"]
        receipt = dict(command_id=command["command_id"], command_digest=cli["_desk_digest"](command),
                       epoch=1, sequence=event["sequence"], event_id=event["event_id"],
                       effect=event["payload"]["effect"])
        body = dict(schema="myrmeon-spot-capital-link/1", previous=head, event=event, receipt=receipt)
        head = cli["_desk_digest"](body)
        assert entry == dict(body=body, pin=head), f'capital link mismatch at {event["sequence"]}'
        links.append(entry)
    actions = [link["body"]["event"]["payload"]["command"]["action"] for link in links]
    expected = ["AUTHORIZE", "ALLOCATE", "ALLOCATE"]
    assert not revoked or late_allocation
    if late_allocation:
        assert count == (7 if revoked else 6)
        expected.extend(["ACTIVATE_CONTRACT", "ACTIVATE_CONTRACT", "ALLOCATE"])
        if revoked:
            expected.append("REVOKE")
    else:
        expected.extend(["ACTIVATE_CONTRACT"] * (count - 3))
    assert actions == expected
    return links


def audit_receipts(svc, peer, rows, commands, pages, ticket, funded, previous=None, *, late_ticket=None):
    """Return the original bytes keyed by opening and each distinct logical order ID."""
    domain = svc["domain"]
    assert svc["mode"] == "LIVE_CONTROLLED" and domain["account"] == "synthetic"
    assert svc["recovery"]["controlled_spot_receipts"] is True
    assert peer.address.startswith("127.0.0.1:") and svc["venue"]["addr"] == peer.address
    if previous is None and late_ticket is None:
        audit_journal(rows, commands, pages, peer, ticket, 1, funded, domain["account"])
    local = [("desk-tickets", ticket, 2, "mixed-manual"), ("A", pages["A"], 3, None), ("B", pages["B"], 4, None)]
    if late_ticket is not None:
        local.append(("desk-tickets", late_ticket, 5, "late-manual"))
    expected = {page["id"] + ".json" for _, page, _, _ in local}
    directory = Path(svc["status_file"]).with_suffix(".placements")
    assert len(expected) == len(local) and not directory.is_symlink()
    expected.add("opening.json")
    assert len(expected) == len(local) + 1

    def files():
        return {p.name for p in directory.glob("*.json")}

    if previous is None:
        wait_for(files, lambda names: expected <= names)
    assert files() == expected
    snapshot = {}
    scope = dict(account="synthetic", venue="binance", product="SPOT", native_account_uid=7819,
                 domain=domain["domain_id"], risk_domain=domain["risk_domain"], run=svc["logical_run"],
                 timeline=svc["timeline"], writer_epoch=1)

    def load_record(key, schema):
        path = directory / (key + ".json")
        assert path.is_file() and not path.is_symlink()
        snapshot[key] = path.read_bytes()
        record = json.loads(snapshot[key], object_pairs_hook=_unique)
        body = record["body"]
        assert record == dict(schema=schema, pin=cli["_desk_digest"](body), body=body)
        return body

    # The manual bid precedes both Worker activations. At this cut A and B
    # have principal but no executable contracts or contract ownership.
    opening = load_record("opening", "myrmeon-spot-opening-record/1")
    if late_ticket is None:
        links = capital_links(directory, rows, 5)
        if previous is None:
            peer.final_capital = links
    else:
        links = capital_links(directory, rows, 6, late_allocation=True)
    assert links[:4] == peer.early_capital and links[:5] == peer.final_capital
    books = {"A": {"cash": "800"}, "B": {"cash": "400"}, "desk-tickets": {"cash": "8800", "personal": True}}
    assert opening == dict(schema="myrmeon-spot-funding/1", scope=scope, quote="USDT", total="10000",
                           books=books, capital_head=links[2]["pin"])
    installs = [e for e in rows if e["type"] == "ORDER_INSTALLED"]
    assert len([e for e in rows if e["type"] == "ORDER_ACKNOWLEDGED"]) == len(local)
    with peer.lock:
        tape = list(peer.tape)
        assert all(e["authenticated"] and e["tls"] and e["response_status"] == 200 for e in tape)
        accounts = [e["response"] for e in tape if e["raw_request_line"].startswith("GET /api/v3/account?")]
        assert accounts and all(a["uid"] == 7819 and a["accountType"] == "SPOT" for a in accounts)
        posts = [e for e in tape if e["method"] != "GET"]
        assert [e["method"] for e in posts] == ["POST"] * len(local)
        assert len(peer.orders) == len({e["response"]["orderId"] for e in posts}) == len(local)
        assert list(peer.orders) == [page["client_order_id"] for _, page, _, _ in local]
        assert set(peer.orders) == peer.submitted and not peer.cancelled.is_set()
        for (name, page, head, request_id), placed, post in zip(local, installs, posts, strict=True):
            client, logical = page["client_order_id"], page["id"]
            assert placed["order_ref"] == logical
            signed_fields(post)
            assert_post(post, client, "105", "0.05")
            raw = post["response"]
            native, fills = peer.orders[client]
            assert not fills and raw == dict(native, fills=[], orderListId=-1, cummulativeQuoteQty="0")
            _fields(name, raw, clientOrderId=client, status="NEW", symbol="BTCUSDT", executedQty="0",
                    side="BUY", type="LIMIT", timeInForce="GTC", price="105", origQty="0.05")
            assert raw["transactTime"] > 0 and str(raw["orderId"]) == page["venue_order_id"]
            event, = [e for e in rows if e["type"] == "ORDER_ACKNOWLEDGED" and e["order_ref"] == logical]
            _fields(name, event, strategy_instance=name, stream_epoch=1, domain_id=scope["domain"],
                    logical_run=scope["run"], auth_generation=placed["auth_generation"])
            body = load_record(logical, "myrmeon-spot-placement-record/1")
            assert body["capital_head"] == links[head]["pin"]
            assert body["admission_revision"] == placed["financial_revision"]
            _fields(name, body, schema="myrmeon-spot-origin/1", scope=scope, logical_order=logical,
                    attempt=event["attempt_ref"], generation=placed["auth_generation"], side="BUY", quantity="0.05",
                    owner=_owner(rows, name, placed, commands, funded["grant"], request_id))
            ack = body["ack"]
            assert ack == event["payload"]["report"]
            _fields(name, ack, schema="myrmeon-venue-report/1", venue="binance", account="synthetic",
                    kind="ACCEPTED", instrument=raw["symbol"], venue_order_id=str(raw["orderId"]),
                    client_order_id=raw["clientOrderId"], price=raw["price"], native_trade_id=None,
                    fee_asset="USDT", fee="0", qty="0", provenance="binance:controlled-spot-placement/1",
                    time=dict(timeline=scope["timeline"], ticks_ns=raw["transactTime"] * 1_000_000))
    if previous is not None:
        assert snapshot == previous, "placement files changed across process exit"
    return snapshot
