"""Run via check_desk_funding.py --scenario split on the isolated loopback fixture."""
from unittest.mock import patch

from check_personal_resume import cold_recovery
from check_supervised_execution import cli, save, write_feed
from check_supervised_retirement import wait_for


LIMITS = dict(daily_loss="100", drawdown_bps=500)


def split_fixture(mode):
    # Change only the synthetic service configuration before the native supervisor starts.
    def configure(path, value):
        if path.name == "service.json":
            assert value["mode"] == "LIVE_CONTROLLED"
            assert value["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
            risk = value["execution_risk"]
            assert risk["manual_operator"] == "private-operator"
            if mode == "statistics":
                risk["statistics"] = True
            else:
                risk["policies"] = [dict(scope="account", **LIMITS)]
        save(path, value)

    return patch("check_supervised_execution.save", configure)


def account_evidence(svc, mode):
    risk = svc["execution_risk"]
    if mode == "statistics":
        assert risk["statistics"] is True and not risk.get("policies")
    else:
        assert risk["policies"] == [dict(scope="account", **LIMITS)]
    basis = None

    def verify(call):
        nonlocal basis
        def read_risk():
            row = call(dict(action="RISK_STATUS", scope="account"))
            assert row["status"] == "OK" and row["policy"] is not None, row.get("reason")
            return row

        row = wait_for(read_risk, lambda r: r["policy"]["durable"] and not r["account_restricted"])
        policy = row["policy"]
        assert policy["revision"] == row["revision"] > 0
        assert not row["account_loss_latched"] and not policy["restricted"] and not policy["loss_latched"]
        state, mark = policy["state"], policy["valuation"]
        if mode == "account":
            assert row["account_valuation_fresh"] is True and policy["valuation_fresh"] is True
            assert state["seed"] == LIMITS and all(state[k] == v for k, v in LIMITS.items())
        else:
            assert row["account_valuation_fresh"] is None and not set(LIMITS).intersection(state)
        assert mark["equity"] == "10000" and mark["net_daily_loss"] == "0"
        assert mark["drawdown_bps"] == 0 and mark["currently_over"] is False
        current = tuple(state[k] for k in ("start_ns", "day_open", "flow", "units", "high_water"))
        if basis is None:
            basis = current
            print("PASS active native account valuation", mode, "equity 10000, loss 0", flush=True)
        assert current == basis, (basis, current)

    return verify


def exercise_split(out, peer, proc, control, bins, db, svc, call, status, check, plan, funded):
    def events():
        cursor = db.cursor()
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            AND payload->'payload'->'command'->>'action'='SPLIT'""",
            ("domain:" + svc["domain"]["domain_id"],))
        return [event for (event,) in cursor.fetchall()]

    def review():
        return cli["desk_split_plan"](svc, status(), command_id="split-a", source_allocation_id="a",
            allocations=[dict(allocation_id="b", strategy_id="B", amount="300", allow_additional_principal=True),
                         dict(allocation_id="c", strategy_id="C", amount="500", allow_additional_principal=False)])

    def confirm(row):
        return cli["desk_principal_confirmation"](row, row["review_sha256"])

    stale = confirm(review())
    assert call(stale, "other")["status"] == "BLOCKED"
    assert call(stale["command"])["status"] == "BLOCKED"
    assert call(dict(stale, review_sha256="0"*64))["status"] == "BLOCKED"
    assert check(800) == funded and not events()

    # Preserve the amount while changing the source revision and its funding history.
    assert call(plan(action="RETURN_PRINCIPAL", command_id="return-100", allocation_id="a", amount="100"))["status"] == "DURABLE"
    check(700)
    assert call(plan(action="ADD_PRINCIPAL", command_id="restore-100", allocation_id="a", amount="100"))["status"] == "DURABLE"
    before = check(800)
    assert call(stale)["status"] == "BLOCKED"
    reviewed = review()
    posting = confirm(reviewed)
    command = posting["command"]
    assert command == stale["command"] and posting != stale
    lookup = dict(action="STATUS", grant_id=command["grant_id"], grant_generation=command["grant_generation"],
                  desktop_commands=[command])
    b, c = command["allocations"]
    # Recompute the public digest so that native admission must check the terms itself.
    for legs in ([], [b, c, c], [b, b], [b, dict(c, strategy_id="D")],
                 [b, dict(c, amount="500.00000001")], [b, dict(c, strategy_id="desk-tickets")]):
        invalid = dict(command, allocations=legs)
        changed = {k: v for k, v in reviewed.items() if k != "review_sha256"}
        total = sum(cli["decimal_cash"](row["amount"]) for row in legs)
        changed.update(request=invalid, destinations=[None] * len(legs), principal_amount=format(total,"f"))
        reply = call(dict(posting, command=invalid, review_sha256=cli["_desk_digest"](changed)))
        assert reply["status"] == "BLOCKED", reply
        assert check(800) == before and not events()
    assert call(lookup)["receipts"] == []
    print("PASS wrong owner, stale review and invalid splits left no receipt, transfer or Journal entry", flush=True)

    durable = call(posting)
    assert durable["status"] == "DURABLE", durable
    assert call(posting) == durable
    assert call(posting, "other")["status"] == "BLOCKED"
    changed = dict(command, allocations=[dict(b, amount="301"), dict(c, amount="499")])
    assert call(dict(posting, command=changed))["status"] == "BLOCKED"
    assert call(dict(lookup, desktop_commands=[changed]))["status"] == "BLOCKED"
    event, = events()
    assert event["payload"]["command"] == command
    assert durable["receipt"]["event_id"] == event["event_id"]
    assert durable["receipt"]["command_digest"] == cli["_desk_digest"](command)

    def verify():
        assert call(lookup)["receipts"] == [durable]
        row = check(800)
        assert row["grant"] == before["grant"] and row["task_committed"] == before["task_committed"]
        books = {a["allocation_id"]: a for a in row["allocations"]}
        assert set(books) == {"a", "b", "c"}
        for key, amount in (("a", "0"), ("b", "300"), ("c", "500")):
            book = books[key]
            assert book["task_id"] == "trend" and book["strategy_id"] == key.upper()
            assert book["free_cash"] == book["managed_principal"] == book["principal"] == amount
            assert book["allow_additional_principal"] is (key != "c")
            sources = book["principal_sources"]
            if key == "a":
                assert sources["split_out"] == "800"
            else:
                assert sources["split_in"] == amount and sources["source_allocation_id"] == "a"
        assert events() == [event] and not peer.submitted

    verify()
    print("PASS single atomic split and exact duplicate, source zero, B 300, C 500, desk 9200", flush=True)

    def inspect(_):
        verify()
        assert call(posting) == durable
        for key, amount, used in (("b", "300", 500), ("c", "500", 0)):
            back = plan(action="RETURN_PRINCIPAL", command_id="return-" + key, allocation_id=key, amount=amount)
            assert call(back)["status"] == "DURABLE"
            check(used)
        restore = plan(action="ADD_PRINCIPAL", command_id="reuse-a", allocation_id="a", amount="800")
        assert call(restore)["status"] == "DURABLE"
        restored = check(800)
        assert {a["allocation_id"]: a["free_cash"] for a in restored["allocations"]} == {"a":"800", "b":"0", "c":"0"}
        assert events() == [event] and call(lookup)["receipts"] == [durable] and not peer.submitted
        print("PASS cold restart, both children returned, original A reused, one split and no orders", flush=True)

    cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                  lambda: peer.submitted, delayed=False, after_recovery=inspect)
