"""Revoke the original controlled desk grant with four live, acknowledged bids."""
from check_desk_receipts import capital_links, live_prefix
from check_supervised_retirement import wait_for
from spot_archive_custody import digest, retain_desk, verify_idle_decision
from spot_receipt_manual import active_workers


REVOKE = dict(action="REVOKE", command_id="revoke-after-manual", grant_id="desk-test", grant_generation=1)


def verify_revoke(links):
    assert len(links) == 7 and links[6]["body"]["previous"] == links[5]["pin"]
    last = links[6]["body"]
    event = last["event"]
    effect = dict(source_book="desk-tickets", credits=[], net_inflow_by_strategy={},
                  remaining_principal="1700", affected_allocations=[])
    assert event["type"] == "CAPITAL_MANAGEMENT_INSTALLED" and event["stream_epoch"] == 1
    assert event["payload"] == dict(schema="myrmeon-capital-management/6", account="synthetic", venue="binance",
                                    product="SPOT", settlement_asset="USDT", command=REVOKE, effect=effect,
                                    authority_time_ms=event["payload"]["authority_time_ms"]), event["payload"]
    assert last["receipt"] == dict(command_id=REVOKE["command_id"], command_digest=digest(REVOKE), epoch=1,
                                   sequence=event["sequence"], event_id=event["event_id"], effect=effect)
    return event


def verify_revoke_revision(events, event, prior_revision, reported_revision):
    """The revoke receipt and the later status without Workers can straddle idle decisions."""
    seq, revision = event["sequence"], event["financial_revision"]
    assert 1 < seq <= len(events) and events[seq - 1] == event
    assert events[seq - 2]["financial_revision"] + 1 == revision
    assert prior_revision < revision
    for i in range(seq, len(events)):
        verify_idle_decision(events[i - 1], events[i])
        assert events[i]["strategy_instance"] in ("A", "B")
    assert reported_revision == events[-1]["financial_revision"] == revision + len(events) - seq
    owners = [e["strategy_instance"] for e in events[seq:]]
    print(f"REVOKE prior_revision={prior_revision} reported_revision={reported_revision} "
          f"verified_idle_decisions={owners}", flush=True)


def revoke_after_manual(peer, proc, db, stream, directory, snapshot, links, status, call):
    if not __debug__:
        raise RuntimeError("Controlled grant verification requires Python assertions")
    original = peer.manual_witness.read()
    assert original["funding"]["links"] == links and len(original["origins"]) == 4
    assert original["funding"]["opening"]["body"]["scope"]["account"] == "synthetic"
    assert peer.address.startswith("127.0.0.1:") and proc.poll() is None
    draw = dict(action="ALLOCATE", command_id="revoked-draw-d", allocation_id="d", task_id="trend",
                strategy_id="D", amount="100", allow_additional_principal=False)
    reviewed = peer.late_plan(**draw)
    before = wait_for(status, lambda r: r["capital"]["projection"] == "DURABLE"
                      and r["capital"]["source_balance"]["funding_evidence_ready"])
    prior = before["capital"]
    active_workers(before)
    assert not prior["grant"]["revoked"] and not prior["grant_expired"]
    assert reviewed["command"] == dict(draw, grant_id="desk-test", grant_generation=1)
    result = peer.revoke(REVOKE)
    assert result["status"] == "OK", result["status"]
    member, = result["members"]
    reply = member["reply"]
    assert reply["status"] == "DURABLE", reply
    assert peer.revoke(REVOKE) == result
    current = wait_for(status, lambda r: r["capital"]["projection"] == "DURABLE"
                       and r["capital"]["grant"]["revoked"] and not r["workers"])
    capital = current["capital"]
    balance = capital["source_balance"]
    assert capital["grant"] == dict(prior["grant"], revoked=True) and not capital["grant_expired"]
    assert balance["funding_evidence_ready"] is balance["exit_evidence_ready"] is False and capital["pending"] is None
    try:
        peer.late_plan(**dict(draw, command_id="new-review-after-revoke"))
    except ValueError as exc:
        assert str(exc) == "Revoked desk grant", str(exc)
    else:
        raise AssertionError("a revoked grant offered another draw")
    blocked = call(reviewed)
    assert blocked["status"] == "BLOCKED" and blocked["reason"] == "invalid input: DESK_CAPITAL_ACCOUNT_EVIDENCE_REQUIRED"
    checked = status()
    assert checked["capital"] == capital and not checked["workers"]
    events = live_prefix(db, stream)
    sealed = capital_links(directory, events, 7, late_allocation=True, revoked=True)
    assert sealed[:6] == links and sealed[-1]["body"]["receipt"] == reply["receipt"]
    event = verify_revoke(sealed)
    revision = event["financial_revision"]
    print(f"REVOKE seq={event['sequence']} revision={revision} payload={event['payload']} "
          f"balance={balance} workers={len(current['workers'])} draw={blocked.get('reason')}", flush=True)
    verify_revoke_revision(events, event, prior["source_balance"]["financial_revision"], balance["financial_revision"])
    for field in ("book", "asset", "free", "reserved", "settlement_due"):
        assert balance[field] == prior["source_balance"][field]
    assert (balance["free"], balance["reserved"], balance["settlement_due"]) == ("8689.4895", "10.5105", "0")
    for field in ("contracts", "allocated_principal", "remaining_principal", "task_remaining", "task_committed"):
        assert capital[field] == prior[field], field
    assert {b["strategy_id"] for b in capital["allocations"]} == {"A", "B", "C"}
    for book in capital["allocations"]:
        old, = [a for a in prior["allocations"] if a["strategy_id"] == book["strategy_id"]]
        for field in ("principal", "free_cash", "deployed_capital"):
            assert book[field] == old[field]
    assert not list(directory.rglob("*.pending"))
    assert {p.stem: p.read_bytes() for p in directory.glob("*.json")} == snapshot
    peer.revoke_witness = retain_desk(peer.custody_dir / "revoked.json", db, stream, snapshot, sealed)
    retained = peer.revoke_witness.read()
    assert retained["origins"] == original["origins"] and retained["funding"]["head"] == sealed[6]["pin"]
    assert retained["events"] == events
    assert retained["events"][:len(original["events"])] == original["events"]
    assert len(original["events"]) < event["sequence"] <= len(retained["events"])
    acks = [e for e in retained["events"] if e["type"] == "ORDER_ACKNOWLEDGED"]
    assert len(acks) == 4 and acks[-1]["sequence"] < event["sequence"]
    assert all(e["financial_revision"] < revision and
               e["payload"]["report"]["time"]["ticks_ns"] // 1_000_000 < event["payload"]["authority_time_ms"]
               for e in acks)
    assert proc.poll() is None
    with peer.lock:
        assert len(peer.orders) == 4 and not peer.cancelled.is_set()
        assert all(o["status"] == "NEW" and not fills for o, fills in peer.orders.values())
        assert [e["method"] for e in peer.tape if e["method"] != "GET"] == ["POST"] * 4
    print("PASS durable revoke, exact duplicate, no Workers, four open GTCs, "
          "fresh review refused and pre-reviewed D draw blocked", flush=True)
    return sealed
