"""Controlled allocation to a new, inactive book while A, B and the desk have open bids."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess

from check_desk_receipts import capital_links, live_prefix
from check_desk_settlement import closed_journal
from check_supervised_execution import cli, save, stop_test_supervisor
from check_spot_archive_service import FLAGS
from check_supervised_retirement import wait_for
from spot_archive_custody import IDENTITY, LAUNCH, digest, retain_desk, verify_idle_decision


def projected_cash(bundle):
    # An independent expected balance used for the replacement configuration
    # and the ledger oracle. Never substitute this for the original opening.
    links = bundle["links"]
    assert len(links) in (6, 7)
    if len(links) == 7:
        from spot_receipt_revoke import verify_revoke
        verify_revoke(links)
    original = bundle["opening"]["body"]
    assert original["capital_head"] == links[2]["pin"]
    assert original["books"] == {"desk-tickets": {"cash": "8800", "personal": True},
                                 "A": {"cash": "800"}, "B": {"cash": "400"}}
    change = links[5]["body"]["event"]["payload"]
    assert change["command"] == dict(action="ALLOCATE", command_id="after-placement-c", allocation_id="c",
                                     task_id="trend", strategy_id="C", amount="100", allow_additional_principal=False,
                                     grant_id="desk-test", grant_generation=1)
    effect = change["effect"]
    assert effect["desk_free_after_ack"] == "8694.74475"
    assert effect["credits"] == [dict(book="C", amount="100")] and effect["net_inflow_by_strategy"] == {"C": "100"}
    assert (effect["committed_principal"], effect["remaining_principal"]) == ("1300", "1700")
    cash = deepcopy(original)
    cash["books"]["desk-tickets"]["cash"] = "8700"
    cash["books"]["C"] = {"cash": "100"}
    return cash, change["authority_time_ms"]


def reject_repinned(command, lane, env, altered, config, db, reader, start, verify_empty, fault, expected):
    """Re-pin the changed archive without changing the independently sealed original evidence."""
    launch = dict(env)
    pin = digest(altered)
    launch[LAUNCH] = json.dumps(dict(json.loads(launch[LAUNCH]), archive=pin))
    config["recovery"]["controlled_spot_archive_sha256"] = pin
    save(lane / "recovery-input.json", altered)
    save(lane / "service.json", config)
    blocked = subprocess.run(command, cwd=lane, env=launch, capture_output=True,
                             timeout=15, creationflags=FLAGS)
    assert blocked.returncode == 1 and expected in blocked.stderr, (fault, blocked.stderr[-240:])
    assert reader.check(start) == 0 and not (lane / "service-status.epoch").exists()
    verify_empty(db, fault)


def reject_changed_principal(command, lane, env, archive, service, db, reader, start, verify_empty):
    """Re-seal local inputs so a new outer hash alone cannot explain a refusal."""
    try:
        for fault in ("stale capital", "missing link", "unreserved desk", "occupied book", "newer admission",
                      "missing manual ACK", "old observer balances"):
            altered = deepcopy(archive)
            config = deepcopy(service)
            funding = altered["funding"]["body"]
            links = funding["links"]
            last = links[-1]["body"]
            event = last["event"]
            payload = event["payload"]
            expected = b"controlled Spot capital history mismatch"
            if fault == "stale capital":
                links.pop()
                expected = b"controlled Spot custody evidence"
            elif fault == "missing manual ACK":
                for cut in altered["cuts"]:
                    cut["origins"] = [r for r in cut["origins"] if r["body"]["owner"]["book"] != "desk-tickets"]
            elif fault == "old observer balances":
                config["allocations"] = [dict(strategy=k, asset="USDT", amount=r["cash"])
                                         for k, r in sorted(funding["opening"]["body"]["books"].items())]
                expected = b"controlled Spot recovery archive does not match"
            elif fault == "newer admission":
                for cut in altered["cuts"]:
                    for record in cut["origins"]:
                        body = record["body"]
                        if body["owner"]["book"] == "B":
                            body["capital_head"] = funding["head"]
                            body["admission_revision"] = event["financial_revision"] + 1
                            record["pin"] = digest(body)
            else:
                if fault == "missing link":
                    last["previous"] = links[-3]["pin"]
                elif fault == "unreserved desk":
                    payload["effect"]["desk_free_after_ack"] = "8700"
                else:
                    payload["command"]["strategy_id"] = "A"
                event["payload_digest"] = digest(payload)
                event["event_id"] = digest({k: event[k] for k in IDENTITY})
                last["receipt"].update(command_digest=digest(payload["command"]), event_id=event["event_id"],
                                       effect=payload["effect"])
                links[-1]["pin"] = digest(last)
            funding["head"] = links[-1]["pin"]
            altered["funding"]["pin"] = digest(funding)
            reject_repinned(command, lane, env, altered, config, db, reader, start, verify_empty, fault, expected)
            print(f"PASS late allocation refused {fault}, zero signed access and unchanged Journal", flush=True)
    finally:
        save(lane / "recovery-input.json", archive)
        save(lane / "service.json", service)


def allocate_after_placement(peer, db, stream, call, status, svc, snapshot, proc, *, manual=None):
    def durable():
        return wait_for(status, lambda row: row["capital"]["projection"] == "DURABLE"
                        and row["capital"]["source_balance"]["funding_evidence_ready"])

    before = durable()
    original = before["capital"]
    assert original["source_balance"]["free"] == "8794.74475"
    assert original["source_balance"]["reserved"] == "5.25525"
    try:
        peer.late_plan(action="ADD_PRINCIPAL", command_id="active-a", allocation_id="a", amount="100")
    except ValueError as exc:
        assert "Reconcile the existing book" in str(exc), str(exc)
    else:
        raise AssertionError("active A accepted a principal review")
    print("PASS active book top-up review refused with A's outstanding order", flush=True)
    draw = dict(action="ALLOCATE", command_id="after-placement-c", allocation_id="c",
                task_id="trend", strategy_id="C", amount="100", allow_additional_principal=False)
    # A and B can still advance the revision with NO_ORDER while the synthetic
    # reviewer runs. A rejected preview is never reused. Confirm a new one
    # only when the original Journal proves that every intervening step was idle.
    current = durable()
    for attempt in range(3):
        preview = cli["desk_principal_plan"](svc, current, **draw)
        assert preview["grant"] == original["grant"]
        reviewed = cli["desk_principal_confirmation"](preview, preview["review_sha256"])
        confirmed = call(reviewed)
        if confirmed["status"] == "DURABLE":
            break
        assert confirmed["status"] == "BLOCKED" and confirmed["reason"] == (
            "invalid input: DESK_PRINCIPAL_REVIEW_CHANGED"), confirmed
        current = durable()
        balance = current["capital"]["source_balance"]
        prior = preview["source_balance"]["financial_revision"]
        latest = balance["financial_revision"]
        assert latest > prior and balance == dict(preview["source_balance"], financial_revision=latest)
        assert current["capital"]["grant"] == original["grant"] and not current["capital"]["pending"]
        rows = live_prefix(db, stream)
        start = max(i for i, row in enumerate(rows) if row["financial_revision"] == prior)
        assert rows[-1]["financial_revision"] >= latest
        for index in range(start + 1, len(rows)):
            verify_idle_decision(rows[index - 1], rows[index])
            assert rows[index]["strategy_instance"] in ("A", "B")
        print(f"PASS stale C review refused at {prior}, idle decisions through {latest}", flush=True)
    else:
        raise AssertionError("No stable C review interval")
    assert call(reviewed) == confirmed
    after = durable()
    capital = after["capital"]
    assert capital["grant"] == original["grant"] and capital["contracts"] == original["contracts"]
    assert {w["strategy_id"]: w["worker_pid"] for w in after["workers"]} == {
        w["strategy_id"]: w["worker_pid"] for w in before["workers"]} and len(after["workers"]) == 2
    assert capital["allocated_principal"] == "1300" and capital["remaining_principal"] == "1700"
    assert capital["task_remaining"] == {"trend": "700"} and capital["task_committed"] == {"trend": "1300"}
    desk = capital["source_balance"]
    assert desk["free"] == "8694.74475" and desk["reserved"] == "5.25525" and desk["settlement_due"] == "0"
    books = {b["strategy_id"]: b for b in capital["allocations"]}
    assert set(books) == {"A", "B", "C"}
    for name, principal, free, deployed in (("A", "800", "794.74475", "5.25525"),
                                             ("B", "400", "394.74475", "5.25525"), ("C", "100", "100", "0")):
        book = books[name]
        assert (book["principal"], book["free_cash"], book["deployed_capital"]) == (principal, free, deployed)
    directory = Path(svc["status_file"]).with_suffix(".placements")
    links = capital_links(directory, live_prefix(db, stream), 6, late_allocation=True)
    assert links[:-1] == peer.final_capital
    edge = links[-1]["body"]
    event = edge["event"]
    assert event["payload"]["command"] == reviewed["command"] and confirmed["receipt"] == edge["receipt"]
    assert event["financial_revision"] > original["source_balance"]["financial_revision"]
    assert event["financial_revision"] <= desk["financial_revision"]
    peer.late_witness = retain_desk(peer.custody_dir / "after-c.json", db, stream, snapshot, links)
    assert proc.poll() is None
    if manual is not None:
        snapshot = manual(after, links, snapshot)
        if not peer.missing_late_ack:
            peer.manual_witness = retain_desk(peer.custody_dir / "after-manual.json", db, stream, snapshot, links)
            assert proc.poll() is None
    revoked = hasattr(peer, "revoke")
    if revoked:
        from spot_receipt_revoke import revoke_after_manual
        links = revoke_after_manual(peer, proc, db, stream, directory, snapshot, links, status, call)
        assert proc.poll() is None
    if peer.missing_late_ack:
        assert proc.poll() is not None and peer.finished.is_set() and not peer.timed_out
    else:
        stop_test_supervisor(proc)
    events, marks = closed_journal(db, stream)
    assert [m[0] for m in marks] == [1]
    peer.early_witness.compare_closed(events, final=False)
    peer.final_witness.compare_closed(events, final=False)
    peer.late_witness = peer.late_witness.compare_closed(events, final=manual is None)
    if peer.missing_late_ack:
        peer.manual_cut_witness = peer.manual_cut_witness.compare_closed(events, final=True)
        assert not list(directory.glob("*.pending"))
        late = peer.manual_cut_witness.read()["events"]
        assert not any(e["type"] in {"TRANSPORT_INSTALLED", "PERSONAL_REQUEST_CHANGED"} for e in events[len(late):])
    elif manual is not None:
        peer.manual_witness = peer.manual_witness.compare_closed(events, final=not revoked)
    if revoked:
        peer.revoke_witness = peer.revoke_witness.compare_closed(events, final=True)
        assert not list(directory.rglob("*.pending"))
    assert capital_links(directory, events, 7 if revoked else 6, late_allocation=True, revoked=revoked) == links
    assert {p.stem: p.read_bytes() for p in directory.glob("*.json")} == snapshot
    assert not any(e["type"] in {"FILL_APPLIED", "ORDER_TERMINAL"} for e in events)
    acks = [e for e in events if e["type"] == "ORDER_ACKNOWLEDGED"]
    count = 3 if manual is None else 4
    assert len(acks) == count - int(peer.missing_late_ack) and acks[2]["sequence"] < event["sequence"]
    if manual is not None and not peer.missing_late_ack:
        assert acks[3]["sequence"] > event["sequence"] and acks[3]["strategy_instance"] == "desk-tickets"
    with peer.lock:
        assert len(peer.orders) == count and not any(fills for _, fills in peer.orders.values())
        assert [entry["method"] for entry in peer.tape if entry["method"] != "GET"] == ["POST"] * count
    print(f"PASS later C allocation sequence={event['sequence']} revision={event['financial_revision']} "
          f"ACKs={[e['sequence'] for e in acks[:3]]} desk_free=8694.74475 reserved=5.25525 "
          "A=800 B=400 C=100 unchanged contracts, no C worker", flush=True)
