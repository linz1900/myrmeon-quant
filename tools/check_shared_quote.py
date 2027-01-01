"""Exercise the ordinary packaged Spot service. Synthetic local peer and private PG only."""
import sys
from check_independent_spot import strategy, desk_post
from contextlib import closing, ExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

from check_supervised_execution import address, cli, database, read, save
from controlled_spot_operator import ControlledSpotOperator
from controlled_spot_peer import NativeSpotPeer, TLS

G = dict(grant_id="independent", grant_generation=1)
FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)
BTC, ETH = "BTCUSDT", "ETHUSDT"


def require(value, context):
    if not value:
        raise AssertionError(context)



from decimal import Decimal
from controlled_spot_peer import now_ms

class IsolatedPeer(NativeSpotPeer):
    def disputed(self, order):
        return False

    def route(self, method, path, params):
        if method=="GET" and path=="/api/v3/order":
            for client,(row,_) in self.orders.items():
                if params.get("origClientOrderId")==client or params.get("orderId")==str(row["orderId"]):
                    return 200, row
        return super().route(method,path,params)

    def balances(self, fault):
        known = sum(Decimal(row["origQty"]) * Decimal(row["price"]) for row, _ in self.orders.values())
        return [dict(asset="USDT", free=str(20-known), locked=str(known)),
                dict(asset="BTC", free="0", locked="0"), dict(asset="ETH", free="0", locked="0")]

    def place(self, params):
        client = params["newClientOrderId"]
        assert client and client not in self.submitted
        assert params["side"] == "BUY" and params["symbol"] in (BTC, ETH)
        quantity = "0.03" if getattr(self, "join", False) and params["symbol"] == BTC else "0.15"
        assert Decimal(params["quantity"]) == Decimal(quantity) and Decimal(params["price"]) == 100
        assert params["type"] == "LIMIT" and params["timeInForce"] == "GTC"
        self.submitted.add(client)
        self.updated = now_ms()
        row = dict(symbol=params["symbol"], side="BUY", orderId=710 + len(self.submitted), orderListId=-1,
                   clientOrderId=client, origQty=quantity, price="100", executedQty="0",
                   cummulativeQuoteQty="0", type="LIMIT", timeInForce="GTC", status="NEW",
                   updateTime=self.updated, transactTime=self.updated)
        self.orders[client] = row, []
        return 200, dict(row, fills=[])

def exercise(bins, folder, pg, db, manual, *, check_window=None, race=False, expiry=False, ending=None,
             account=False, join=False):
    assert __debug__ and folder.is_absolute()
    symbols = (BTC, ETH)
    fault = dispute = None
    contracts = {"C": None}
    folder.mkdir()
    op = ControlledSpotOperator(bins, folder, account="local-history")
    for k in ("APPDATA", "HOME", "USERPROFILE", "MYRMEON_DATA_ROOT"):
        op.env[k] = str(op.profile)
    with ExitStack() as stack:
        peer = stack.enter_context(closing(IsolatedPeer(op.keys, folder)))
        peer.join = join
        class Buy:
            @staticmethod
            def rules(name, compare):
                return [dict(id="buy", when=dict(kind="ALWAYS"),
                        action=dict(kind="PLACE_NATIVE",side="BUY",price=dict(kind="CONST", value="100"),
                                    quantity=dict(kind="CONST",value="0.03" if name == "B" else "0.15"),reduce_only=False,
                                    native_order=dict(order_type="LIMIT",time_in_force="GTC")))]
        contract = strategy(op, "C", ETH, dispute=Buy())
        definition = contract["definition"]
        definition.update(desk_limits_v2={"max_order": "15"}, shared_quote_v1="ACCOUNT_FREE")
        if expiry or ending:
            # A legacy dedicated book remains private until its deadline.
            del definition["shared_quote_v1"]
        digest = lambda value: hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        contract.update(config_digest=digest(definition))
        boot = folder / "boot"
        boot.write_text("isolated-" + secrets.token_hex(10))
        common = dict(token=secrets.token_hex(16), boot_file=str(boot), timeline="controlled-spot")
        journal = dict(common, bind=address(), pg=pg, state_dir=str(folder / "journal"),
                       max_received=200000, ready_file=str(folder / "journal-ready.json"))
        sources = [dict(venue="binance-spot", product="SPOT", instrument=BTC,
                        authorized_scope="data:controlled:read"),
                   dict(venue="binance", product="SPOT", instrument=ETH, channels=["BOOK_SNAPSHOT","OBSERVATION"],
                        authorized_scope="data:controlled:read")]
        if join:
            # Both Workers use the synthetic snapshot schema from strategy().
            sources[0] = dict(sources[1], instrument=BTC)
        domain_id = "scope-" + secrets.token_hex(5)
        svc = dict(common, bind=address(), control_token=secrets.token_hex(16), mode="LIVE_CONTROLLED",
                   logical_run="isolated-" + domain_id, client_namespace="spot" + secrets.token_hex(3),
                   domain=dict(domain_id=domain_id, risk_domain=domain_id, account=op.account, venue="binance",
                               instrument=BTC, product="SPOT",
                               spot_instruments=[dict(instrument=ETH, base="ETH", quote="USDT", strategies=["C"])]),
                   base="BTC", quote="USDT", fee_bps=0, risk_contract_version="risk/1",
                   balances={"USDT": "20"}, inventory=[],
                   allocations=[dict(strategy="desk-tickets", asset="USDT", amount="20")],
                   limits=dict(max_order_notional="20", min_order_notional="0.01",
                               max_in_flight_notional="50.05", max_open_orders=4 if fault == "slots" else 5,
                               price_band_bps=10000),
                   capital=dict(cap="20", policy="FIXED_CAPITAL"),
                   execution_authorizations=[], market_sources=sources,
                   execution_risk=dict(manual_operator="private-operator", account_watch=True,
                                       refresh_ms=5000, valid_ms=20000),
                   rate_capacity=1000, rate_refill_per_second=1000, order_deadline_ns=5_000_000_000,
                   venue=op.venue(peer.address, TLS / "ca.der"), recovery=dict(pg=pg),
                   journal=dict(addr=journal["bind"], token=common["token"]),
                   ready_file=str(folder / "service-ready.json"), status_file=str(folder / "service-status.json"),
                   stop_file=str(folder / "stop.json"))

        svc["account_policy"] = dict(schema="personal-policy/1",
                                     sources={k: "EXPLICIT" for k in ["capital.cap", *svc["limits"]]})
        assert "capital_fixture_authority_dir" not in svc
        procs = []

        def stop(proc):
            if proc.poll() is None:
                proc.kill()
            proc.wait(10)

        def start(exe, name, cfg, persistent=True):
            path = folder / (name + ".json")
            save(path, cfg)
            with (folder / (name + ".log")).open("xb") as log:
                proc = subprocess.Popen([bins / ("myrmeon-" + exe + ".exe"), "--config", path],
                                        cwd=folder, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                        creationflags=FLAGS, env=op.env)
            stack.callback(stop, proc)
            if persistent:
                procs.append((name, proc))
            return proc

        def wait(test, label, seconds=10):
            end = time.monotonic() + seconds
            while time.monotonic() < end:
                for name, p in procs:
                    require(p.poll() is None, name + " exited")
                try:
                    value = test()
                    if value:
                        return value
                except (FileNotFoundError, PermissionError):
                    pass
                time.sleep(.04)
            raise TimeoutError(label)

        def status():
            return read(folder / "service-status.json")

        def events():
            cursor = db.cursor()
            cursor.execute("SELECT payload FROM myrmeon_journal.journal_events "
                           "WHERE stream_id=%s ORDER BY epoch,sequence", ("domain:" + domain_id,))
            return [r for (r,) in cursor.fetchall()]

        sequences = {}

        def send(symbol, step, bid=99):
            path = folder / (step + ".jsonl")
            sequences[symbol] = sequences.get(symbol, 0) + 1
            tick = time.time_ns()//1_000_000
            with path.open("w") as stream:
                print(json.dumps(dict(lastUpdateId=100,bids=[["99","10"],["95","10"]],asks=[["101","10"],["105","10"]])),file=stream)
                for i in range(1,450):
                    print(json.dumps(dict(e="depthUpdate",E=tick+200*i,s=BTC,U=100+i,u=100+i,
                                          b=[["99","10"]],a=[["101","10"]])),file=stream)
            cfg = dict(common, logical_run=svc["logical_run"], service_addr=svc["bind"], dataset=str(path),
                       ready_file=str(folder / (step + "-ready.json")), raw_dir=str(folder / ("raw-" + step)),
                       venue="binance-spot", instrument=symbol, interval_ms=200, loop=False, limit=0, start_sequence=sequences[symbol],
                       feed_mode="wire", wire_protocol="binance-spot", publish_depth=5, raw_queue=1024, authorized_scope="data:controlled:read",
                       product="SPOT")
            start("reader", step, cfg)
            wait(lambda: read(folder / (step + "-ready.json")), "reader startup")

        start("journal", "journal", journal)
        wait(lambda: read(folder / "journal-ready.json"), "Journal startup")
        service = start("trading-service", "service", svc)
        wait(lambda: read(folder / "service-ready.json")["status"] == "READY", "Service startup")
        wait(lambda: status()["responsibilities"]["risk"]["account_watch"]["trusted"], "account watch")
        now = time.time_ns() // 1_000_000
        grant = dict(G, action="AUTHORIZE", command_id="authorize", principal_limit="20",
                     expires_at_ms=now + (24000 if expiry else 180000), instruments=list(symbols),
                     task_limits=dict(desktop=dict(max_principal="20", allow_additional_principal=True)))
        grant["principal_source"] = dict(schema="myrmeon-desk-principal/1", rule="REVOLVING",
                book="desk-tickets", mode=svc["mode"], venue="binance", product="SPOT",
                account=op.account, settlement_asset="USDT", strategies_by_task=dict(desktop=sorted(contracts)),
                rotation_tasks=["desktop"])
        op.grant(folder / "service.json", "private-operator", grant)
        print("durable grant", flush=True)

        def query(operation, key, **fields):
            path = folder/"request.json"
            save(path, dict(operation=operation, request_id=key, **fields))
            row = subprocess.run([op.exe, "--config", op.profile/"control.json", "--action", "personal-order",
                                 "--request", path, "--command-id", secrets.token_hex(16)], timeout=10,
                                 env=op.env, cwd=folder, capture_output=True, creationflags=FLAGS)
            require(row.returncode == 0, row.stderr)
            return json.loads(row.stdout)

        def read_control(action="status", writer=None):
            args = [op.exe, "--config", op.profile / "control.json", "--action", action]
            if writer is not None:
                args += ["--command-id", writer]
            proc = subprocess.run(args, env=op.env, cwd=folder, timeout=8, capture_output=True, creationflags=FLAGS)
            require(proc.returncode == 0, proc.stderr)
            return json.loads(proc.stdout)

        def refresh():
            prior = read_control()
            writer = prior["writer_instance_id"]
            assert "refresh_ticket" not in read_control("account-refresh", "wrong-writer")
            ticket = read_control("account-refresh", writer)["refresh_ticket"]
            def complete():
                proof = read_control()
                watch = proof["responsibilities"]["risk"]["account_watch"]
                assert writer == proof["writer_instance_id"]
                if watch["read_finished"] >= ticket:
                    assert watch["trusted"] and watch["read_matched"] >= ticket, watch
                    return watch
            watch = wait(complete, "fresh service observation", 18)
            print("read", ticket, watch["last_match_ns"], watch["cash"], flush=True)
            return watch["cash"]

        def call(request):
            path = folder / "command.json"
            save(path, request)
            proc = subprocess.run([op.exe, "--config", op.profile / "control.json", "--action", "capital",
                                   "--principal", "private-operator", "--request", path,
                                   "--command-id", secrets.token_hex(16)], timeout=15, env=op.env,
                                  cwd=folder, capture_output=True, creationflags=FLAGS)
            require(proc.returncode == 0, proc.stderr)
            return json.loads(proc.stdout)

        allocation = dict(G, action="ALLOCATE", command_id="fund-C", strategy_id="C", allocation_id="C",
                          task_id="desktop", amount="19" if manual else "1", allow_additional_principal=True)
        if account:
            # Exercise the shipped contract encoder against the native validator.
            # Redirect only its executable lookup to the supplied candidate.
            from unittest.mock import patch
            request = dict(execution_scope=dict(venue="binance", product="SPOT", instrument=ETH),
                           manifest=definition["manifest"], program=definition["program"])
            terms = dict(G, command_id="activate-C", strategy_request=request,
                         contract_id=contract["contract_id"], generation=1, kind="CONTINUOUS",
                         expires_at_ms=now + 160000, allocation_id="C")
            def candidate(name):
                assert name == "examples/validate_strategy_manifest"
                return bins / (name + (".exe" if os.name == "nt" else ""))
            with patch.dict(cli["capital_contract"].__globals__, binary=candidate):
                exact = cli["capital_contract"](terms, svc["mode"], desk_limits={"max_order": "15"},
                                                account_task="desktop")
            terms_for_worker = terms
            activate = dict(exact, action="ACTIVATE_CONTRACT")
        else:
            row = desk_post(call, allocation)
            require(row["status"] == "DURABLE", row)
            activate = dict(G, action="ACTIVATE_CONTRACT", command_id="activate-C",
                            contract=dict(contract, expires_at_ms=now + (14000 if expiry else 160000)))
        wait(lambda: call(dict(action="STATUS"))["capital"]["source_balance"]["funding_evidence_ready"],
             "activation funding evidence", 15)
        review = call(dict(action="PREFLIGHT", command=activate))
        require(review["status"] == "PREFLIGHTED", review)
        row = call(dict(action="CONFIRM_CONTRACT", command=activate, review_sha256=review["review_sha256"]))
        require(row["status"] == "DURABLE", row)
        wait(lambda: any(w["worker_ready"] for w in call(dict(action="STATUS"))["workers"]), "Worker startup")
        if account:
            cap = call(dict(action="STATUS"))["capital"]
            book, = cap["allocations"]
            assert cap["source_balance"]["free"] == "20" and cap["allocated_principal"] == "0", cap
            assert book["account_task_v1"] == "desktop" and book["principal"] == "0", book
            assert book["order_cash_capacity"] == "20" and not peer.writes, book
            print("account contract ready, zero principal, 20 free", flush=True)
        if ending:
            assert refresh()["available"] == "1"
            if ending == "revoke":
                op.revoke(folder / "service.json", "private-operator",
                          dict(G, action="REVOKE", command_id="withdraw"))
                wait(lambda: call(dict(action="STATUS"))["capital"]["grant"]["revoked"], "revoked grant")
            else:
                path = folder / "stop-contract.json"
                save(path, dict(operation="STATUS", contract=contract["contract_id"]))
                ctl = [op.exe, "--config", op.profile/"control.json"]
                def request(*args):
                    return json.loads(subprocess.check_output(ctl + list(args), env=op.env, cwd=folder,
                        creationflags=FLAGS, timeout=10))
                row = request("--action", "operator-contract", "--command-id", secrets.token_hex(16), "--request", path)
                assert row["strategy"] == "C" and row["capital_stop_generation"] == 1, row
                save(path, dict(schema="myrmeon-capital-stop/1", target_digest=row["capital_stop_target"]))
                stop_args = ["--action", "stop", "--strategy", "C", "--command-id", secrets.token_hex(16),
                        "--reason", "manual strategy stop", "--request", path]
                for _ in range(2):
                    assert request(*stop_args)["durable_ack"]
                def ends():
                    return [e for e in events() if e["payload"].get("schema") == "myrmeon-contract-ended/1"]
                assert len(wait(ends, "contract end")) == 1
            assert not peer.writes
        if expiry:
            assert refresh()["available"] == "1"
            def observed(schema):
                return [e for e in events() if e["payload"].get("schema") == schema]
            closed = "myrmeon-desk-contract-expired/1"
            ended = "myrmeon-grant-expired/1"
            wait(lambda: observed(closed), "contract expiry", 22)
            assert not observed(ended) and refresh()["available"] == "20"
            wait(lambda: observed(ended), "grant expiry", 20)
            assert len(observed(closed)) == len(observed(ended)) == 1
            assert not peer.writes
        capacity = refresh()
        assert capacity["available"] == "20"
        if expiry or ending:
            assert (capacity["desk_free"], capacity["shared_free"], capacity["ledger_free"]) == ("1", "19", "20"), capacity
        if check_window:
            check_window(bins.parent, folder, op.env)
            assert not peer.writes
            return
        if not join:
            send(BTC, "mark")
        intent = dict(execution_id="manual", execution=dict(base="BTC",quote="USDT"), fee_upper_bps=0,
                      max_order="15", order=dict(side="BUY", order_type="LIMIT", time_in_force="GTC",
                                                quantity="0.15",price="100"))
        terms = cli["personal_terms"](intent, svc["domain"], time.time_ns()+90_000_000_000, 1)

        def preview():
            result = query("PREVIEW", "manual", terms=terms)
            return None if str(result.get("reason", "")).startswith("EXECUTION_BOOK_") else result

        def trigger(instrument=ETH):
            key = "tick-" + instrument
            path = folder / (key + ".jsonl")
            path.write_text(json.dumps(dict(ts_ns=time.time_ns(), last_price="100",
                bids=[dict(price=str(99-i), qty="5") for i in range(5)],
                asks=[dict(price=str(101+i), qty="5") for i in range(5)])) + "\n")
            cfg = dict(common, logical_run=svc["logical_run"], service_addr=svc["bind"], dataset=str(path),
                       ready_file=str(folder / (key + "-ready.json")), raw_dir=str(folder / (key + "-raw")),
                       venue="binance", instrument=instrument, interval_ms=150, loop=False, limit=0, start_sequence=1,
                       feed_mode="legacy", publish_depth=5, raw_queue=1024, authorized_scope="data:controlled:read",
                       product="SPOT")
            require(start("reader", key, cfg, False).wait(15) == 0, key)

        if race:
            from concurrent.futures import ThreadPoolExecutor
            from threading import Barrier
            review = wait(preview, "manual review")
            require(review["allowed"], str(review)[:500])
            barrier = Barrier(2, timeout=5)
            def submit_manual():
                barrier.wait()
                return query("SUBMIT", "manual", terms=terms, review_sha256=review["review_sha256"])
            with ThreadPoolExecutor(max_workers=2) as pool:
                attempt = pool.submit(submit_manual)
                barrier.wait()
                trigger()
                print("concurrent submit", attempt.result().get("status"))
        elif manual:
            review = wait(preview, "manual review")
            require(review["allowed"], str(review)[:500])
            for _ in range(2):
                query("SUBMIT", "manual", terms=terms, review_sha256=review["review_sha256"])
        else:
            trigger()
        wait(lambda: len(peer.writes) == 1, "one accepted order")
        wait(lambda: any(o["state"] == "ACKED" for o in status()["responsibilities"]["orders"]), "ACK")
        after = refresh()
        assert after["available"] == "5" and after["reserved"] == "15", after
        if expiry or ending:
            draws = [e["payload"]["shared_sources"] for e in events() if "shared_sources" in e["payload"]]
            assert draws == [{"C": "14"}], draws
            assert len(peer.writes) == len(peer.submitted) == 1 and peer.writes[0]["symbol"] == BTC
            assert not call(dict(action="STATUS"))["workers"]
            print("PASS", ending or "expiry", "14 drawn on demand, sent once, 15 held, 5 available")
            return
        if join:
            # Keep the first Worker's ACKed order live across the second confirmation.
            old = call(dict(action="STATUS"))
            old_grant = old["capital"]["grant"]
            original, = peer.submitted
            assert old_grant["principal_source"]["strategies_by_task"] == {"desktop": ["C"]}
            assert cli["_desk_binding"](svc, call(dict(action="STATUS"))) == old_grant["credential_binding"]
            b = strategy(op, "B", BTC, dispute=Buy())
            request_b = dict(execution_scope=dict(venue="binance", product="SPOT", instrument=BTC),
                             manifest=b["definition"]["manifest"], program=b["definition"]["program"])
            terms_b = dict(terms_for_worker, command_id="activate-B", strategy_request=request_b,
                           contract_id=b["contract_id"], allocation_id="B")
            with patch.dict(cli["capital_contract"].__globals__, binary=candidate):
                joined = cli["capital_contract"](terms_b, svc["mode"], desk_limits={"max_order": "3"},
                         account_task="desktop", add_strategy_grant_sha256=cli["_desk_digest"](old_grant))
            add = dict(joined, action="ACTIVATE_CONTRACT")
            pre = call(dict(action="PREFLIGHT", command=add))
            require(pre["status"] == "PREFLIGHTED", pre)
            assert call(dict(action="STATUS"))["capital"]["grant"] == old_grant
            confirm = dict(action="CONFIRM_CONTRACT", command=add, review_sha256=pre["review_sha256"])
            for _ in range(2):
                ack = call(confirm)
                require(ack["status"] == "DURABLE", ack)
            def both():
                current = call(dict(action="STATUS"))
                workers = current["workers"]
                return current if len(workers) == 2 and all(w["worker_ready"] for w in workers) else None
            updated = wait(both, "original and new Workers")
            expected = json.loads(json.dumps(old_grant))
            expected["principal_source"]["strategies_by_task"]["desktop"] = ["B", "C"]
            assert updated["capital"]["grant"] == expected
            assert sorted((r["strategy_id"], r["principal"]) for r in updated["capital"]["allocations"]) == [("B", "0"), ("C", "0")]
            assert len(peer.writes) == 1 and refresh()["reserved"] == "15"
            trigger(BTC)
            wait(lambda: len(peer.writes) >= 2, "new strategy delivery", 12)
            wait(lambda: sum(o["state"] == "ACKED" for o in status()["responsibilities"]["orders"]) == 2, "both ACKs")
            final = refresh()
            assert both() and len(peer.writes) == len(peer.submitted) == 2
            assert [w["symbol"] for w in peer.writes] == [ETH, BTC]
            assert peer.orders[original][0]["status"] == "NEW"
            assert (final["available"], final["reserved"]) == ("2", "18"), final
            draws = [e["payload"]["shared_sources"] for e in events() if "shared_sources" in e["payload"]]
            assert draws == [{"desk-tickets": "15"}, {"desk-tickets": "3"}], draws
            print("PASS add B to running C, repeated confirmation, unchanged grant terms, both ACKed, 18 held, 2 free")
            return
        if race:
            manual = peer.writes[0]["symbol"] == BTC
        if manual:
            if not race:
                trigger()
            reason = wait(lambda: status()["domains"]["decision_refusals"] or status()["domains"]["admission_rejects"], "refusal")
            print("worker refusal", reason)
            require("INSUFFICIENT_FUNDS" in str(reason), reason)
        else:
            verdict = wait(preview, "insufficient balance")
            assert not verdict["allowed"] and verdict.get("reason") == "INSUFFICIENT_FUNDS", verdict
            print("second request", verdict.get("reason"))
        assert len(peer.writes) == 1 and len(peer.submitted) == 1
        assert peer.writes[0]["symbol"] == (BTC if manual else ETH)
        if account:
            draws = [e["payload"]["shared_sources"] for e in events() if "shared_sources" in e["payload"]]
            assert draws == ([] if manual else [{"desk-tickets": "15"}]), draws
            print("journal draws", draws)
        print("PASS", "manual first" if manual else "worker first", "one write, 15 held, 5 available")

if __name__ == "__main__":
    assert sys.argv[3] in ("worker", "manual", "race", "expiry", "revoke", "end", "account", "account-race", "account-manual", "account-join")
    bins = Path(sys.argv[1]).resolve(strict=True)
    pg_bin = Path(sys.argv[2]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="spot-isolation-") as t:
        root=Path(t)
        with database(root, pg_bin) as db:
            folder=root/"lane"
            try:
                exercise(bins,folder,read(root/"test.json")["pg"], db, sys.argv[3] in ("manual", "expiry", "end", "revoke", "account-manual"),
                         account=sys.argv[3].startswith("account"), race=sys.argv[3] in ("race", "account-race"),
                         join=sys.argv[3] == "account-join",
                         expiry=sys.argv[3] == "expiry",
                         ending=sys.argv[3] if sys.argv[3] in ("end", "revoke") else None)
            except Exception:
                for name in ("service","journal","mark-old"):
                    log=folder/(name+".log")
                    if log.exists():
                        print(name,log.read_text(errors="replace")[-350:])
                raise
