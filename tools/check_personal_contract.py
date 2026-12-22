"""Expiry, a partial desk split and a cold restart on isolated loopbacks only."""
import argparse
from datetime import datetime, timezone
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch
import uuid


class FixtureProcess(subprocess.Popen):
    """Keep test children inside the disposable process group on Unix failures."""
    def __init__(self, cmd, *args, **kwargs):
        self.supervisor = os.name == "posix" and Path(cmd[0]).name == "myrmeon-supervisor"
        if self.supervisor:
            kwargs["start_new_session"] = True
        super().__init__(cmd, *args, **kwargs)

    def terminate(self):
        if self.supervisor and self.poll() is None:
            os.killpg(self.pid, signal.SIGTERM)
        else:
            super().terminate()


def venue_terms(svc):
    claim, = svc["venue"]["claims"]
    return dict(market=claim["market"], outcome="Yes", asset_id=claim["asset_id"], tick_size=claim["tick_size"])


def check(out, bins, proc, control, refresh, posts, scope, binding, verify_active):
    from check_personal_resume import cold_recovery
    from check_supervised_execution import cli, read, save
    from check_supervised_retirement import Retirement, wait_for

    svc = read(out / "service.json")
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["addr"].startswith("127.0.0.1:")
    assert svc["venue"]["adapter"].endswith("_NATIVE_LOOPBACK") and not svc["execution_authorizations"]
    assert svc["execution_risk"]["manual_operator"] == "private-operator"
    domain = svc["domain"]
    asset = svc["quote"]
    opening = int(svc["allocations"][0]["amount"])
    principal = "private-operator"
    grant_id = "checked-grant"
    member = dict(service_config=str(out / "service.json"), control_config=str(out / "control.json"),
                  principal=principal, account_id=domain["account"], credential_revision=svc["venue"]["credential_revision"],
                  product=domain["product"], venue=domain["venue"], instrument=domain["instrument"], asset=asset)

    def call(request):
        path = out / "contract-probe.json"
        save(path, request)
        return control("--config", member["control_config"], "--action", "capital",
                       "--principal", principal, "--request", str(path), "--command-id", uuid.uuid4().hex)

    def status():
        return call(dict(action="STATUS"))

    def ready(amount):
        row = wait_for(status, lambda s: s.get("capital", {}).get("source_balance", {}).get("funding_evidence_ready"))
        cap = row["capital"]
        assert cap["projection"] == "DURABLE" and int(cap["source_balance"]["free"]) == opening - amount
        assert int(cap["allocated_principal"]) == amount and int(cap["remaining_principal"]) == 12 - amount
        assert not row["workers"] and not cap["contracts"] and not posts()
        return row

    def manual_preview(key, expected):
        state = control("--config", member["control_config"], "--action", "status")
        intent = dict(kind="SINGLE_EXECUTION", execution_id=key, fee_upper_bps=svc["fee_bps"])
        if asset == "USDT":
            intent.update(execution=dict(scope, base=svc["base"], quote=asset), max_order="12",
                          order=dict(side="BUY", order_type="LIMIT", time_in_force="GTC", quantity="0.1", price="101"))
        else:
            intent.update(venue_terms(svc), max_order="6",
                          order=dict(side="BUY", order_type="GTC", quantity="10", price="0.5"))
        terms = cli["personal_terms"](intent, domain, time.time_ns() + 45_000_000_000, state["auth_generation"])
        review = wait_for(lambda: cli["personal_control"](out, "PREVIEW", key, terms=terms), lambda r: r["allowed"])
        assert review["review_sha256"] == cli["_desk_digest"](terms) and not posts()
        if asset == "USDT":
            assert review["available"] == str(expected), review
        print("PASS", asset, key, "native manual preview, no order submitted yet")
        return dict(terms=terms, review_sha256=review["review_sha256"])

    manual_preview("before-grant", opening)
    now = time.time_ns() // 1_000_000
    first = cli["desk_authorization_plan"](svc, status(), command_id="grant-A",
        expires_at_ms=now + 600_000, now_ms=now, terms=dict(grant_id=grant_id, principal_limit="12",
            instruments=[domain["instrument"]], tasks=dict(trend=dict(
                max_principal="12", allow_rotation=True, allow_additional_principal=False, strategies=["A", "B", "C"]))))
    bundle = dict(batch_id=grant_id, asset_limits={asset: "12"}, lanes=[dict(member, request=first["request"])])
    reply = control("capital", "grant", data=bundle)
    assert reply["status"] == "OK", reply
    ready(0)
    price = dict(kind="CONST", value="0.5")
    action = dict(kind="PLACE_NATIVE", side="BUY", native_order=dict(order_type="FAK"),
                  total_pusd=dict(kind="CONST", value="5.5"), price=price)
    rules = [dict(id="never", when=cli["compare"](price, "GT", "1"), action=action)]
    if asset == "USDT":
        rules = Retirement("flat").rules("SPOT")[:1]
    spec = cli["compose"]("A", scope, binding, rules)
    checked = cli["native"]("myrmeon-replay", "--research", request=dict(spec, action="compose"))
    assert checked["ok"], checked.get("validation")
    req = checked["request"]
    expiry = (now // 1000 + 480) * 1_000_000_000
    intent = dict(max_order="8", strategy=req, kind="CONTINUOUS", fee_upper_bps=svc["fee_bps"],
                  expires_at=datetime.fromtimestamp(expiry//10**9, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))
    if asset == "pUSD":
        intent.update(venue_terms(svc))
        del intent["fee_upper_bps"]
    writes = []
    preflights = []
    lost = {}
    dispatch = cli["_desk_control"]

    def interrupt(lane, request):
        # Exercise the real IPC. Withhold only the durable reply from the caller.
        reply = dispatch(lane, request)
        action = request["action"]
        if action == "PREFLIGHT":
            preflights.append(dict(action="CONFIRM_CONTRACT", command=request["command"],
                                   review_sha256=reply["review_sha256"]))
        if action in ("CONFIRM_PRINCIPAL", "CONFIRM_CONTRACT"):
            stage = "allocate" if action == "CONFIRM_PRINCIPAL" else "activate"
            assert stage not in lost and reply["status"] == "DURABLE", reply
            lost[stage] = reply["receipt"]
            assert lost[stage]["command_id"] == request["command"]["command_id"]
            raise OSError("synthetic lost ACK")
        return reply

    def submit(review=None):
        args = argparse.Namespace(language="en", confirm=review and review["review_sha256"],
                                  reviewed_book=review and review["book"],
                                  begin_submission=lambda: writes.append(review["book"]["contract"]))
        with patch.dict(cli["_desk_contract"].__globals__, _desk_control=interrupt):
            return cli["_desk_contract"](args, out, svc, intent, req, expiry)

    def interrupted(review, stage):
        try:
            submit(review)
        except cli["BookSubmissionError"] as exc:
            assert exc.book_result["stage"] == stage and stage in lost
            book = review["book"]
            folder = cli["_book_folder"](out, book["contract"], book["attempt"])
            assert not (folder / (stage + "-reply.json")).exists()
        else:
            raise AssertionError("lost ACK reported as success")

    def receipt(review, stage):
        row = cli["book_status"](out, svc, review["book"], review["review_sha256"])
        assert row["stages"][stage]["status"] == "DURABLE", row["stages"][stage]
        return row["stages"][stage]["receipt"]

    # Contract review can never allocate. The owner funds a book separately.
    try:
        submit()
    except ValueError as exc:
        assert "Funding" in str(exc) and not writes and not preflights
    else:
        raise AssertionError("contract silently created a book")
    allocation = cli["desk_principal_plan"](svc, ready(0), action="ALLOCATE", command_id="fund-A",
                   allocation_id="book-A", task_id="trend", strategy_id="A", amount="10",
                   allow_additional_principal=False)
    draw = cli["desk_principal_confirmation"](allocation, allocation["review_sha256"])

    def draw_receipt():
        state = call(dict(action="STATUS", grant_id=grant_id, grant_generation=1,
                          desktop_commands=[draw["command"]]))
        result, = state["receipts"]
        assert result["status"] == "DURABLE"
        return result["receipt"]

    writes.append(draw["command"]["command_id"])
    try:
        interrupt(out,draw)
    except OSError:
        assert lost["allocate"] == draw_receipt()
    else:
        raise AssertionError("lost funding ACK reported as success")
    funded = ready(10)
    assert call(draw)["receipt"] == lost["allocate"]
    assert len(writes) == 1 and ready(10)["capital"] == funded["capital"]
    print("PASS", asset, "single draw after duplicate, no Worker or order")
    original = submit()
    assert original["desk_activation"] and len(preflights) == 1
    assert len(writes) == 1 and ready(10)["capital"] == funded["capital"]

    # A changed cap needs its own preflight, even if the request has a valid new digest.
    reviewed = preflights[0]
    cmd = reviewed["command"]
    contract = cmd["contract"]
    definition = contract["definition"]
    limits = dict(definition["desk_limits_v2"], max_order="9")
    changed = dict(definition, desk_limits_v2=limits)
    tampered = dict(contract, definition=changed, config_digest=cli["_desk_digest"](changed))
    denied = call(dict(reviewed, command=dict(cmd, contract=tampered)))
    assert denied["status"] == "BLOCKED" and ready(10)["capital"] == funded["capital"], denied
    print("PASS", asset, "reviewed order cap cannot be raised")

    def shutdown(child):
        # Have the Supervisor reap its own Journal, Reader and Service before recovery.
        report = cli["lane_command"](argparse.Namespace(command="shutdown", lane=out))
        assert report["pid"] == child.pid and report["state"] == "EXITED"
        assert child.wait(timeout=8) == 0

    def stopped():
        denied = call(preflights[0])
        assert denied["status"] == "BLOCKED" and not posts(), denied
        shutdown(proc)

    def after_allocation(child):
        ready(10)
        assert draw_receipt() == lost["allocate"]
        denied = call(preflights[0])
        assert denied["status"] == "BLOCKED" and "CAPITAL_MATCHING_PREFLIGHT_REQUIRED" in denied["reason"], denied
        ready(10)
        print("PASS", asset, "lost allocation ACK recovered, STOP and restart reject prior preflight")
        nonlocal expiry
        if verify_active is None:
            expiry = (int(time.time()) + 20) * 10**9
            intent["expires_at"] = datetime.fromtimestamp(expiry // 10**9, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        activation = submit()
        assert activation["desk_activation"] and activation["book"]["funding"]["action"] == "DESK_REUSE"
        assert len(preflights) == 2 and preflights[0]["review_sha256"] != preflights[1]["review_sha256"]
        interrupted(activation, "activate")
        assert len(writes) == len(set(writes)) == 2 and receipt(activation, "activate") == lost["activate"]
        live = wait_for(status, lambda row: any(w["worker_ready"] for w in row["workers"]))
        assert len(live["workers"]) == 1 and not posts()
        contract, = live["capital"]["contracts"]
        assert contract["contract_id"] == activation["book"]["contract"]
        assert contract["definition"]["desk_limits_v2"] == dict(max_order="8")
        assert "reinvest_bps" not in live["capital"]["allocations"][0]
        assert live["capital"]["source_balance"]["free"] == str(opening-10)
        ticket = manual_preview("with-active-strategy", opening - 10)
        print("PASS", asset, "independent confirmation, ready Worker, no second transfer")

        def lease_active(ref):
            save(out / "operator-check.json", dict(operation="STATUS", contract=ref))
            operator = control("--config", member["control_config"], "--action", "operator-contract",
                               "--request", str(out / "operator-check.json"), "--command-id", uuid.uuid4().hex)
            assert operator["status"] == "OK" and operator["strategy"] == "A", operator
            return operator["lease_active"]

        wait_for(lambda: lease_active(contract["contract_id"]), bool)

        def finish(current):
            ack = control("--config", member["control_config"], "--action", "stop",
                          "--command-id", uuid.uuid4().hex, "--reason", "fixture-finished")
            assert ack["durable_ack"]
            shutdown(current)

        # A separate synthetic GTC test uses the same authenticated account.
        # The normal recovery probe never submits an order.
        if verify_active is not None:
            verify_active(out, ticket, status, posts)
            finish(child)
            return

        def inspect(recovered):
            restored = status()
            cap = restored["capital"]
            assert cap["contracts"] == live["capital"]["contracts"] and not restored["workers"]
            assert cap["source_balance"]["free"] == str(opening-10) and cap["allocated_principal"] == "10"
            book, = cap["allocations"]
            assert book["principal"] == book["free_cash"] == book["managed_principal"] == "10"
            assert draw_receipt() == lost["allocate"]
            assert receipt(activation, "activate") == lost["activate"]
            assert not posts() and len(writes) == 2
            assert not lease_active(contract["contract_id"])
            print("PASS", asset, "lost activation ACK recovered, both receipts match, no rearm or posts")
            # A restart could otherwise close v1 again after reading the clock, masking a lost event.
            from check_supervised_execution import pg
            params = svc["recovery"]["pg"]
            assert params["host"] == "127.0.0.1" and params["database"] == "interval_test"

            def journal():
                with pg.connect(**params) as db:
                    cur = db.cursor()
                    cur.execute("""SELECT event_id, payload->'payload' FROM myrmeon_journal.journal_events
                        WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
                        ORDER BY epoch, sequence""", ("domain:" + domain["domain_id"],))
                    return cur.fetchall()

            def expiry_record(rows):
                return [(eid, data) for eid, data in rows if data["schema"] == "myrmeon-desk-contract-expired/1"]

            assert contract["generation"] == 1 and live["capital"]["allocations"][0]["revolving"]["closed_contract_generation"] == 0
            time.sleep(max(0, expiry / 10**9 + .01 - time.time()))
            wait_for(status, lambda s: s["capital"]["allocations"][0]["revolving"]["closed_contract_generation"] == 1)
            event, = expiry_record(wait_for(journal, expiry_record))
            fact = event[1]
            assert fact["strategy_id"] == "A" and fact["generation"] == 1 and fact["contract_id"] == contract["contract_id"]
            assert fact["expires_at_ms"] == expiry // 10**6 <= fact["authority_time_ms"]

            def closed(stage, split=False):
                current = status()
                state = current["capital"]
                assert state["projection"] == "DURABLE" and state["pending"] is None
                assert state["contracts"] == live["capital"]["contracts"]
                assert state["allocated_principal"] == "10" and state["source_balance"]["free"] == str(opening-10)
                assert not current["workers"] and not lease_active(contract["contract_id"]) and not posts()
                by_owner = {row["strategy_id"]: row for row in state["allocations"]}
                principals = {k: v["principal"] for k, v in by_owner.items()}
                assert principals == ({"A": "8", "B": "1", "C": "1"} if split else {"A": "10"})
                assert all(row["free_cash"] == row["managed_principal"] == row["principal"] for row in by_owner.values())
                assert all(row["trading_limit"] == row["free_cash"] for row in by_owner.values())
                generations = {k: v["revolving"]["closed_contract_generation"] for k, v in by_owner.items()}
                assert generations == ({"A": 1, "B": 0, "C": 0} if split else {"A": 1}), generations
                rows = journal()
                assert expiry_record(rows) == [event]
                actions = [row["command"]["action"] for _, row in rows if "command" in row]
                assert actions.count("ALLOCATE") == actions.count("ACTIVATE_CONTRACT") == 1, actions
                assert actions.count("SPLIT") == int(split) and "ADD_PRINCIPAL" not in actions, actions
                assert draw_receipt() == lost["allocate"] and receipt(activation, "activate") == lost["activate"]
                print("PASS", asset, stage, principals, "closed_contract_generation", generations,
                      "same single expiry event, no Worker, lease or orders")

            closed("automatic expiry before split")

            def after_expiry(restarted):
                closed("cold restart before split")
                before = wait_for(status, lambda s: s["capital"]["source_balance"]["funding_evidence_ready"])
                plan = cli["desk_split_plan"](svc, before, command_id="split-after-v1",
                    source_allocation_id=book["allocation_id"], allocations=[
                        dict(allocation_id="book-" + name, strategy_id=name, amount="1",
                             allow_additional_principal=False) for name in ("B", "C")])
                cmd = cli["desk_principal_confirmation"](plan, plan["review_sha256"])
                reply = call(cmd)
                assert reply["status"] == "DURABLE" and reply["receipt"]["command_id"] == "split-after-v1", reply
                closed("after partial split", split=True)

                def verify_closed(final):
                    closed("cold restart after split", split=True)
                    new = cli["native"]("myrmeon-replay", "--research",
                                        request=dict(spec, strategy_version="v2", action="compose"))["request"]
                    end = (int(time.time()) + 120) * 10**9
                    fresh = dict(intent, strategy=new, expires_at=datetime.fromtimestamp(
                        end // 10**9, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))
                    def renew(review=None):
                        args = argparse.Namespace(language="en", confirm=review and review["review_sha256"],
                            reviewed_book=review and review["book"], begin_submission=lambda: writes.append(review["book"]["contract"]))
                        return cli["_desk_contract"](args, out, svc, fresh, new, end)
                    review = renew()
                    assert review["desk_activation"] and review["book"]["generation"] == 2 and not status()["workers"]
                    assert renew(review)["status"] == "CONTRACT_COMMITTED"
                    wait_for(lambda: lease_active(review["book"]["contract"]), bool)
                    current = status()
                    assert len(current["workers"]) == 1 and current["workers"][0]["worker_ready"]
                    assert current["capital"]["allocated_principal"] == "10" and len(writes) == 3
                    assert current["capital"]["source_balance"]["free"] == str(opening-10)
                    owner = next(b for b in current["capital"]["allocations"] if b["strategy_id"] == "A")
                    assert owner["trading_limit"] == owner["principal"] == "8"
                    print("PASS", asset, "v2 reauthorized after v1 expiry, no extra draw, active lease")
                    finish(final)
                    assert not posts()

                cold_recovery(out, bins, restarted, control, refresh, posts, delayed=False,
                              after_stop=lambda: shutdown(restarted), after_recovery=verify_closed)

            cold_recovery(out, bins, recovered, control, refresh, posts, delayed=False,
                          after_stop=lambda: shutdown(recovered), after_recovery=after_expiry)

        cold_recovery(out, bins, child, control, refresh, posts, delayed=False,
                      after_stop=lambda: shutdown(child), after_recovery=inspect)

    cold_recovery(out, bins, proc, control, refresh, posts, delayed=False,
                  after_stop=stopped, after_recovery=after_allocation)


def run(verify_active=None):
    parser = argparse.ArgumentParser(description=verify_active.__doc__ if verify_active else __doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.add_argument("--venue", choices=("binance", "polymarket"), default="polymarket")
    parser.set_defaults(personal=True, pool_fixture=True,
                        second_spot=False, supervised_reader=True, full_desk=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Run without -O or PYTHONOPTIMIZE so all checks are active.")
    from check_owner_reuse import Peer
    from check_supervised_execution import EXE, cli, database, read, supervised, write_feed
    from check_supervised_retirement import Retirement

    def exercise(out, bins, proc, control, refresh, posts, scope, binding):
        with patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE)):
            check(out, bins, proc, control, refresh, posts, scope, binding, verify_active)


    args.bin_dir = args.bin_dir.resolve()
    args.pg_bin = args.pg_bin.resolve()
    required = [args.bin_dir / ("myrmeon-" + name + EXE) for name in
                ("control", "replay", "supervisor", "journal", "reader", "trading-service", "strategy-worker")]
    required.append(args.bin_dir / "examples" / ("validate_strategy_manifest" + EXE))
    required.extend(args.pg_bin / (name + EXE) for name in ("initdb", "pg_ctl"))
    for path in required:
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"Missing executable {path}")
    with tempfile.TemporaryDirectory() as directory:
        # Recovery takes the existing owner lock one directory above the lane parent.
        root = Path(directory) / "owner-fixture"
        root.mkdir()
        with database(root, args.pg_bin), patch.object(subprocess, "Popen", FixtureProcess):
            if args.venue == "polymarket":
                import check_owner_claims
                with patch.object(sys, "argv", [__file__, "--personal", "--reader-resume-check", "--no-whole-account"]):
                    check_owner_claims.exercise(root, args.bin_dir, desk_check=exercise)
            else:
                retirement = Retirement("flat")
                retirement.peer = Peer
                with supervised(args, root, "SPOT", "graph", retirement=retirement) as (out, peer, proc, _, _, control, env):
                    with patch.dict(os.environ, env):
                        from check_strategy_paper import fixture
                        scope, binding, *_ = fixture(None, "SPOT", None)
                        scope["venue"] = "binance"
                        assert not (out / "worker.json").exists()
                        exercise(out, args.bin_dir, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                                 lambda: peer.submitted, scope, binding)


if __name__ == "__main__":
    run()
