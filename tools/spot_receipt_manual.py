"""Fourth controlled Spot bid after the allocation to C, with or without its original ACK."""
from copy import deepcopy
import json
import time
import uuid

from check_desk_parallel import ReceiptPeer, _fields, audit_attempt
from check_desk_receipts import audit_receipts, live_prefix
from check_supervised_execution import cli, save
from check_supervised_retirement import wait_for
from spot_archive_custody import digest


def active_workers(row):
    pids = {w["strategy_id"]: w["worker_pid"] for w in row["workers"] if w["worker_ready"] and not w["error"]}
    assert len(row["workers"]) == len(set(pids.values())) == 2 and set(pids) == {"A", "B"} and all(pids.values())
    return pids


def place_after_allocation(out, control, peer, svc, status, db, stream, commands, pages, ticket, funded,
                           after, links, snapshot, *, proc):
    if not __debug__:
        raise RuntimeError("Controlled manual order verification requires Python assertions")
    assert isinstance(peer, ReceiptPeer) and svc["mode"] == "LIVE_CONTROLLED"
    assert svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK" and peer.address.startswith("127.0.0.1:")
    assert svc["venue"]["addr"] == peer.address and svc["domain"]["account"] == "synthetic"
    assert svc["execution_risk"]["manual_operator"] == "private-operator" and svc["fee_bps"] == 10
    assert peer.late_witness.read()["funding"]["links"] == links and len(links) == 6
    assert peer.early_records.items() <= snapshot.items()
    workers = active_workers(after)
    allocation = links[-1]["body"]["event"]
    allocated = allocation["payload"]["authority_time_ms"]
    key = "late-manual"

    def order(operation, **fields):
        path = out / "late-manual.json"
        save(path, dict(operation=operation, request_id=key, **fields))
        return control("--config", str(out / "control.json"), "--action", "personal-order",
                       "--request", str(path), "--command-id", uuid.uuid4().hex)

    generation = control("--config", str(out / "control.json"), "--action", "status")["auth_generation"]
    assert generation == allocation["auth_generation"]
    intent = dict(execution_id=key, execution=dict(base="BTC", quote="USDT"), fee_upper_bps=10, max_order="12",
                  order=dict(side="BUY", order_type="LIMIT", time_in_force="GTC", quantity="0.05", price="105"))
    terms = cli["personal_terms"](intent, svc["domain"], time.time_ns() + 90_000_000_000, generation)
    review = wait_for(lambda: order("PREVIEW", terms=terms), lambda r: r.get("allowed") is True)
    _fields(key, review, status="OK", request_id=key, review_sha256=digest(terms), available="8694.74475",
            budget="5.25", fee="0.00525", reserve="5.25525")
    assert int(review["observed_at_ns"]) // 1_000_000 > allocated
    with peer.lock:
        assert len(peer.orders) == 3 and all(o["status"] == "NEW" and not f for o, f in peer.orders.values())
    submitted = order("SUBMIT", terms=terms, review_sha256=review["review_sha256"])
    _fields(key, submitted, status="OK", request_id=key)
    if peer.missing_late_ack:
        return interrupt_manual(peer, proc, svc, db, stream, links, snapshot, terms)
    live = wait_for(lambda: order("STATUS"), lambda r: r.get("state") == "ACKED")
    _fields(key, live, status="OK", request_id=key, funds_reserved=True)
    late, = live["orders"]
    _fields(key, late, id=live["order_id"], filled="0", fills=[], reserved_cash="5.25525",
            reserved_qty="0", reserved_fee="0", cancelable=True)
    assert "CANCEL" in live["actions"]
    current = wait_for(status, lambda r: r["capital"]["projection"] == "DURABLE"
                       and r["capital"]["source_balance"]["funding_evidence_ready"])
    assert active_workers(current) == workers
    capital = current["capital"]
    assert all(capital[k] == after["capital"][k] for k in ("grant", "contracts", "task_remaining", "task_committed"))
    _fields(key, capital["source_balance"], book="desk-tickets", asset="USDT", free="8689.4895",
            reserved="10.5105", settlement_due="0")
    rows = wait_for(lambda: live_prefix(db, stream),
                    lambda events: any(e["type"] == "ORDER_ACKNOWLEDGED" and e["order_ref"] == late["id"]
                                       for e in events))
    latest = audit_receipts(svc, peer, rows, commands, pages, ticket, funded, late_ticket=late)
    assert snapshot.items() <= latest.items()
    related = [e for e in rows if e["order_ref"] == late["id"]]
    placed, = [e for e in related if e["type"] == "ORDER_INSTALLED"]
    audit_attempt(placed, related)
    assert placed["financial_revision"] <= capital["source_balance"]["financial_revision"]
    admitted = audit_manual_admission(svc, rows, allocation, placed, terms, late["client_order_id"])
    logical = placed["order_ref"]
    acks = [e for e in rows if e["type"] == "ORDER_ACKNOWLEDGED"]
    times = [e["payload"]["report"]["time"]["ticks_ns"] // 1_000_000 for e in acks]
    assert max(times[:3]) < allocated < times[3] and acks[3]["order_ref"] == logical
    print(f"PASS late-manual C_ms={allocated} admission_ns={admitted['at_ns']} ACK_ms={times[3]} "
          f"sequence={acks[3]['sequence']} revision={placed['financial_revision']} head=6 "
          "four open GTC bids, desk_free=8689.4895 reserved=10.5105 Workers A and B active", flush=True)
    return latest


def audit_manual_admission(svc, rows, allocation, placed, terms, client):
    key = "late-manual"
    allocated = allocation["payload"]["authority_time_ms"]
    generation = allocation["auth_generation"]
    request = rows[placed["sequence"] - 2]
    _fields(key, request, type="PERSONAL_REQUEST_CHANGED", financial_revision=placed["financial_revision"])
    admitted = request["payload"]
    _fields(key, admitted, request="ADMITTED", terms=terms, terms_sha256=digest(terms), sequence=request["sequence"])
    assert allocation["sequence"] < request["sequence"] and allocation["financial_revision"] < placed["financial_revision"]
    assert allocated < admitted["at_ns"] // 1_000_000 and admitted["at_ns"] < int(terms["deadline_ns"])
    logical = digest(dict(schema="personal-order/1", domain=svc["domain"]["risk_domain"], digest=digest(terms)))
    assert logical == placed["order_ref"] and placed["strategy_instance"] is None
    fields = dict(client_order_id=client, venue="binance", product="SPOT", instrument="BTCUSDT",
                  auth_generation=generation, side="BUY", qty="0.05", price="105", reserved_cash="5.25525",
                  reserved_qty="0", native_order=dict(order_type="LIMIT", time_in_force="GTC"))
    _fields(key, placed["payload"], request_id=key, personal_book="desk-tickets", created_logical_ns=admitted["at_ns"],
            **fields)
    _fields(key, admitted["approved"], logical_order_id=logical, mode="LIVE_CONTROLLED", strategy_instance="desk-tickets",
            economic_revision=placed["financial_revision"], domain=svc["domain"]["risk_domain"], **fields)
    return admitted


def interrupt_manual(peer, proc, svc, db, stream, links, snapshot, terms):
    """Stop with the signed fourth bid booked at the peer and no HTTP response to the writer."""
    from pathlib import Path
    from check_desk_receipts import audit_blocked_posts
    from check_supervised_execution import stop_test_supervisor
    from spot_archive_custody import retain_desk

    directory = Path(svc["status_file"]).with_suffix(".placements")
    logical = digest(dict(schema="personal-order/1", domain=svc["domain"]["risk_domain"], digest=digest(terms)))
    assert logical not in snapshot and len(snapshot) == 4
    try:
        assert peer.blocked.wait(10), "missing fourth signed bid"
        wait_for(lambda: live_prefix(db, stream),
                 lambda rows: any(e["order_ref"] == logical and e["type"] == "TRANSPORT_INSTALLED"
                                  and e["payload"]["kind"] == "WRITER_STARTED" for e in rows), seconds=3)
        assert proc.poll() is None and not peer.released.is_set()
        assert {p.stem: p.read_bytes() for p in directory.glob("*.json")} == snapshot
        assert not list(directory.glob("*.pending"))
        peer.manual_cut_witness = retain_desk(peer.custody_dir / "lost-late-manual.json", db, stream, snapshot, links)
        assert proc.poll() is None and not peer.released.is_set()
        stop_test_supervisor(proc)
        assert proc.poll() is not None and not peer.timed_out
    finally:
        peer.released.set()
    assert peer.finished.wait(5) and not peer.timed_out

    held = peer.manual_cut_witness.read()
    earlier = peer.late_witness.read()
    assert held["funding"] == earlier["funding"] and held["origins"] == earlier["origins"]
    rows = held["events"]
    assert rows[:len(earlier["events"])] == earlier["events"]
    installed = [e for e in rows if e["type"] == "ORDER_INSTALLED"]
    assert len(installed) == len({e["order_ref"] for e in installed}) == 4
    assert {e["order_ref"] for e in installed[:3]} == set(snapshot) - {"opening"}
    placed = installed[-1]
    assert placed["order_ref"] == logical and placed["sequence"] > len(earlier["events"])
    posts = audit_blocked_posts(peer, installed)
    last = posts[-1]
    allocation = links[-1]["body"]["event"]
    client = last["params"]["newClientOrderId"]
    audit_manual_admission(svc, rows, allocation, placed, terms, client)
    assert last["response"]["transactTime"] > allocation["payload"]["authority_time_ms"]
    assert last["response"]["clientOrderId"] == client
    acks = [e for e in rows if e["type"] == "ORDER_ACKNOWLEDGED"]
    assert [a["order_ref"] for a in acks] == [e["order_ref"] for e in installed[:3]]
    assert acks[-1]["sequence"] < allocation["sequence"]
    for ack, post in zip(acks, posts[:3], strict=True):
        report = ack["payload"]["report"]
        assert report["venue_order_id"] == str(post["response"]["orderId"])
        assert report["time"]["ticks_ns"] // 1_000_000 < allocation["payload"]["authority_time_ms"]
    facts = [e for e in rows if e["order_ref"] == logical and e["type"] == "TRANSPORT_INSTALLED"]
    kinds = [e["payload"]["kind"] for e in facts]
    assert kinds in (["WRITER_STARTED"], ["WRITER_STARTED", "HANDED_OFF"]), kinds
    attempt = digest(dict(schema="myrmeon-send-attempt/1", order=logical,
                          auth_generation=placed["auth_generation"], writer_attempt=0))
    for fact in facts:
        assert placed["sequence"] < fact["sequence"]
        _fields("fourth bid", fact, attempt_ref=attempt, strategy_instance="desk-tickets", stream_epoch=1,
                auth_generation=placed["auth_generation"])
        _fields("fourth bid", fact["payload"], logical_order_id=logical, attempt_id=attempt)
    print(f"PASS interrupted late-manual before headers, installed={placed['sequence']} "
          f"revision={placed['financial_revision']} transport={kinds} four signed bids, three original ACKs", flush=True)
    return snapshot


def _changed_archive(archive, fault):
    """Change every occurrence, preserving the discovery prefix and the original launcher's commitment."""
    altered = deepcopy(archive)
    links = altered["funding"]["body"]["links"]
    event = links[-1]["body"]["event"]
    claims = archive["cuts"][-1]["origins"]
    assert len(claims) == 4
    desk = {r["body"]["owner"]["request_id"]: r["body"] for r in claims if r["body"]["owner"]["kind"] == "PERSONAL"}
    early = desk["mixed-manual"]
    late = deepcopy(desk["late-manual"])
    owner, ack = late["owner"], late["ack"]
    if fault == "duplicate client":
        ack["client_order_id"] = early["ack"]["client_order_id"]
    elif fault == "duplicate native":
        ack["venue_order_id"] = early["ack"]["venue_order_id"]
    elif fault == "wrong attempt":
        late["attempt"] = early["attempt"]
    elif fault == "older head":
        late["capital_head"] = links[-2]["pin"]
    elif fault == "tied admission":
        late["admission_revision"] = event["financial_revision"]
    elif fault in ("tied ACK", "early ACK"):
        ack["time"]["ticks_ns"] = (event["payload"]["authority_time_ms"] - int(fault == "early ACK")) * 1_000_000
    elif fault in ("duplicate request", "changed price", "changed fee", "low cap", "excess hold"):
        # Recompute the full chain so the check reaches semantic validation.
        terms = owner["request"]["order"]
        if fault == "duplicate request":
            owner["request_id"] = owner["request"]["request_id"] = "mixed-manual"
        elif fault == "changed price":
            terms["price"] = "106"
        elif fault == "changed fee":
            terms["fee_upper_bps"] = terms["market_spec"]["fee_upper_bps"] = 9
        elif fault == "low cap":
            terms["max_order"] = "5.24999999"
        else:
            terms["quantity"] = late["quantity"] = "83"
            terms["max_order"] = "9000"
        owner["request_digest"] = digest(owner["request"])
        late["logical_order"] = digest(dict(schema="personal-order/1", domain=late["scope"]["risk_domain"],
                                            digest=owner["request_digest"]))
        late["attempt"] = digest(dict(schema="myrmeon-send-attempt/1", order=late["logical_order"],
                                     auth_generation=late["generation"], writer_attempt=0))
    elif fault == "missing ACK":
        del late["ack"]
    elif fault == "copied alias":
        # The observation's fifth bid duplicates the fourth bid's client and economics.
        ack["venue_order_id"] = str(int(ack["venue_order_id"]) + 1)
    else:
        assert fault in ("missing early desk", "missing B", "missing late receipt")
    remove = {"missing early desk": "mixed-manual", "missing B": "B", "missing late receipt": "late-manual"}
    for cut in altered["cuts"]:
        records = []
        for record in cut["origins"]:
            identity = record["body"]["owner"]
            name = identity.get("request_id", identity["book"])
            if name == remove.get(fault):
                continue
            records.append(dict(body=late, pin=digest(late)) if name == "late-manual" else record)
        cut["origins"] = records
    assert digest(altered) != digest(archive)
    return altered


def reject_changed_manual(command, lane, env, archive, service, db, reader, start, verify_empty):
    from spot_receipt_principal import reject_repinned
    try:
        for fault in ("duplicate client", "duplicate native", "wrong attempt", "duplicate request", "older head",
                      "tied admission", "tied ACK", "early ACK", "changed price", "changed fee", "low cap", "excess hold",
                      "missing ACK", "missing early desk", "missing B", "missing late receipt", "copied alias"):
            altered = _changed_archive(archive, fault)
            expected = (b"controlled Spot custody evidence" if fault in ("missing late receipt", "copied alias")
                        else b"controlled Spot capital history mismatch")
            reject_repinned(command, lane, env, altered, deepcopy(service), db, reader, start, verify_empty, fault, expected)
            print(f"PASS late manual refused {fault}, zero signed access and unchanged Journal", flush=True)
    finally:
        save(lane / "recovery-input.json", archive)
        save(lane / "service.json", service)
