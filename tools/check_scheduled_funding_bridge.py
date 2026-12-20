"""U03 service-only regression. No desktop window, external venue or pre-existing database."""
import argparse
import os
from pathlib import Path
import tempfile
import time
from unittest.mock import patch

from check_desktop_funding_bridge import (
    Peer, Retirement, bridge_environment, database, read, request, supervised, wait_for,
)


def check(out, env, db, peer):
    svc = read(out / "service.json")
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
    assert svc["venue"]["addr"] == peer.address and peer.address.startswith("127.0.0.1:")
    account = svc["domain"]["account"]
    assert account.startswith("fixture-") and not peer.submitted
    period = 8500

    def rpc(method, **params):
        # request() waits for this single-use bridge to exit before returning.
        return request(env, "funding_" + method, dict(environment="live", account_id=account, **params))

    def post(action, **terms):
        plan = rpc("preview", input=dict(action=action, **terms))
        identity = plan["review_id"]
        result = rpc("confirm", review_id=identity, digest=plan["digest"])
        assert result["stage"] in ("DURABLE", "PENDING"), (action, result["stage"])
        wait_for(lambda: rpc("status", operation_id=identity), lambda row: row["stage"] == "DURABLE")

    def journal():
        cursor = db.cursor()
        cursor.execute("""SELECT sequence, payload->'payload' FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            AND payload->'payload'->'command'->>'action' IN ('SET_PROFIT_POLICY','SETTLE_PROFIT')
            ORDER BY sequence""", ("domain:" + svc["domain"]["domain_id"],))
        return cursor.fetchall()

    def book():
        view = rpc("view")
        assert view["manual_free"] == "9000"
        row, = view["books"]
        assert row["free"] == "1000" and row["strategy_id"] == "A"
        assert (row["schedule"], row["period_ms"], row["reinvest_bps"]) == ("PERIODIC", period, 3000)
        return row

    post("authorize", grant_id="timer", max_principal="3000", task_id="trend", task_limit="2000",
         strategy_ids=["A"], max_reinvest_bps="3000", allow_additional_principal=True,
         allow_rotation=True, expires_at_ms=str(time.time_ns() // 1_000_000 + 1_800_000))
    post("allocate", allocation_id="a", strategy_id="A", task_id="trend", amount="1000",
         allow_additional_principal=True)
    # The owner must confirm the post-allocation financial cut before any
    # further mutation. The allocation receipt alone does not imply readiness.
    wait_for(lambda: rpc("view"), lambda v: any("profit_policy" in b["allowed_actions"] for b in v["books"]))
    post("profit_policy", allocation_id="a", reinvest_bps="3000", period_ms=str(period))
    before = book()
    assert before["settlement_sequence"] == "0"
    (_, policy), = journal()
    due = policy["authority_time_ms"] + period
    assert before["next_due_ms"] == due and time.time_ns() // 1_000_000 < due
    assert policy["command"]["reinvest_bps"] == 3000 and policy["command"]["period_ms"] == period

    # No bridge process is alive here. Observe the Journal without a control call.
    rows = wait_for(journal, lambda entries: len(entries) >= 2)
    (_, _), (sequence, receipt) = rows
    assert receipt["command"]["action"] == "SETTLE_PROFIT"
    assert receipt["command"]["due_at_ms"] == due
    assert receipt["command"]["command_id"].startswith("scheduled-profit-")
    assert due <= receipt["authority_time_ms"] < due + period
    assert all(receipt["effect"][field] == "0" for field in ("net_realized", "increment", "reinvested", "retained"))
    after = book()
    assert after["settlement_sequence"] == str(sequence)
    assert after["next_due_ms"] == due + period
    assert journal() == rows and not peer.submitted
    print("PASS 3000 bps, 8500 ms, one zero-increment settlement while disconnected, "
          "new bridge reads the Journal sequence and next due, zero orders")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.set_defaults(personal=True, terminal=True, single_first=True, pool_fixture=True,
                        second_spot=False, supervised_reader=True, full_desk=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Run with assertions enabled")
    args.bin_dir = args.bin_dir.resolve(strict=True)
    retirement = Retirement("flat")
    retirement.peer = Peer
    clean = {k: v for k, v in os.environ.items() if not k.startswith("MYRMEON_")}
    with patch.dict(os.environ, clean, clear=True), tempfile.TemporaryDirectory() as folder:
        root = Path(folder).resolve()
        with database(root, args.pg_bin.resolve(strict=True)) as db:
            with supervised(args, root, "SPOT", "graph", retirement=retirement) as (out, peer, _, _, _, _, env):
                check(out, bridge_environment(out, env, args.bin_dir), db, peer)
