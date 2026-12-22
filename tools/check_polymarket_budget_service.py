"""Run two local native protocol settlements and one SDK-managed Paper lane. Requires pg8000."""
import argparse
import asyncio
from contextlib import closing
import hashlib
import json
import os
import subprocess
import sys
import time
import uuid
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "mcp"))
from mcp import Client, StdioServerParameters
from product_probe import EXE, HERE, save, setup

STRATEGY = "research-spot"
PRODUCT = "PREDICTION_CLAIM"
DEADLINE = 4_000_000_000


def read(path):
    # A Windows replace can briefly deny a new open of the retiring file.
    # Retry only known rotating snapshots. Never retry any submitted operation.
    for attempt in range(6):
        try:
            return json.loads(path.read_bytes())
        except (PermissionError, FileNotFoundError):
            if attempt==5 or os.name!="nt" or path.name not in ("worker-state.json","service-status.json"):
                raise
            time.sleep(.01)


def read_lines(path):
    return [json.loads(line) for line in path.read_bytes().splitlines() if line] if path.is_file() else []


async def until(inspect, label, seconds=24):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = inspect()
        if result:
            return result
        await asyncio.sleep(.06)
    raise AssertionError("timeout waiting for " + label)


class Children:
    def __init__(self, run):
        self.run = run
        self.procs = {}
        self.env = os.environ.copy()

    def start(self, role, cmd, payload=None):
        with (self.run / (role + ".log")).open("wb") as log:
            process = subprocess.Popen(list(map(str, cmd)), stdin=subprocess.PIPE if payload else subprocess.DEVNULL,
                                       stdout=log, stderr=subprocess.STDOUT, env=self.env)
            self.procs[role] = process
            if payload:
                process.stdin.write(json.dumps(payload).encode())
                process.stdin.close()

    async def ready(self, role):
        def check():
            if self.procs[role].poll() is not None:
                # A finite Reader may have cleanly archived the entire tape.
                if self.procs[role].returncode != 0 or not (self.run / (role + "-ready.json")).exists():
                    raise RuntimeError(role + " failed; see " + str(self.run / (role + ".log")))
            return (self.run / (role + "-ready.json")).is_file()
        await until(check, role + " ready")

    def close(self):
        for p in reversed(list(self.procs.values())):
            if p.poll() is None:
                p.terminate()
            p.wait(timeout=6)


def replay_input(path, asset, condition, roundtrip=False):
    start = time.time_ns()
    with path.open("w", encoding="utf-8") as f:
        for i in range(300):
            at = start + i * 90_000_000
            if i == 0:
                wire = {"event_type": "book", "market": condition, "asset_id": asset, "timestamp": str(at // 1_000_000),
                        "bids": [{"price": "0.25", "size": "100"}], "asks": [{"price": "0.50", "size": "100"}]}
            else:
                wire = {"event_type": "price_change", "market": condition, "timestamp": str(at // 1_000_000),
                        "price_changes": [{"asset_id": asset, "side": "BUY", "price": "0.25", "size": str(100 + i)}]}
            if roundtrip and i>=45:
                wire["price_changes"][0].update(price="0.60")
                if i==45:
                    wire["price_changes"][:0]=[dict(asset_id=asset,side="SELL",price="0.50",size="0"),
                                               dict(asset_id=asset,side="SELL",price="0.65",size="100")]
            f.write(json.dumps({"text": json.dumps(wire), "received_at_ns": at, "available_at_ns": at}) + "\n")


async def case(args, version, name):
    import pg8000.dbapi as pg
    directory, uid, principal = setup(argparse.Namespace(out=args.out / name, pg_config=args.pg_config))
    children = Children(directory)
    sdk = args.bin_dir
    binary = lambda n: sdk / (n + EXE)
    native = name != "paper"
    mode = "LIVE_CONTROLLED" if native else "PAPER"
    info = read(args.market_data / "scope-and-public-reads.json")["markets"][version]
    gamma = next(v for v in read(args.market_data / info["source"])["markets"] if v["id"] == info["id"])
    market = {k: gamma[k] for k in ("id", "version", "conditionId", "outcomes", "positionIds", "clobTokenIds", "negRisk") if k in gamma}
    docs = subprocess.check_output([binary("myrmeon-reader"), "--polymarket-claims"], input=json.dumps([market]).encode())
    claim = json.loads(docs)[0]["outcomes"][0]
    assert claim["asset_id"] == info["selected"]
    scope = {"venue": "polymarket", "instrument": claim["instrument"], "product": PRODUCT}
    lane = "polymarket-" + scope["instrument"]
    cfg = read(directory / "service.json")
    cfg.update(mode=mode, base=scope["instrument"], quote="pUSD", fee_bps=1000, order_deadline_ns=DEADLINE,
               balances={scope["instrument"]: "0", "pUSD": "20"}, allocations=[{"strategy": STRATEGY, "asset": "pUSD", "amount": "20"}],
               market_sources=[{**scope, "authorized_scope": "data:public:polymarket"}])
    cfg["domain"].update(scope)
    if name=="crash-before-response":
        cfg["recovery"]["pg"] = read(args.pg_config)["pg"]
    cfg["limits"]["price_band_bps"] = 10000
    cfg["capital"]["cap"] = "20"
    control = read(directory / "control.json")
    control.update(mode=mode, scope=lane)
    save(directory / "control.json", control)
    bindings = [b for b in claim["source_bindings"] if b["channel"] in ("BOOK_SNAPSHOT","BOOK_DELTA")]
    pg_cfg = read(args.pg_config)["pg"]
    assert pg_cfg["host"] in ("127.0.0.1", "::1") and pg_cfg["database"] != "postgres"
    db = pg.connect(**pg_cfg)
    db.autocommit = True

    def events():
        with closing(db.cursor()) as cur:
            cur.execute("SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY epoch,sequence", ("domain:" + uid,))
            return [v[0] for v in cur.fetchall()]

    async def call(client, tool, inputs):
        result = await client.call_tool(tool, inputs)
        data = result.structured_content or {}
        if result.is_error or not data.get("ok"):
            raise AssertionError(tool + " returned " + str(data.get("validation", {}).get("errors") or data)[:1500])
        return data

    def start(role, exe):
        children.start(role, [binary(exe), "--config", directory / (role + ".json")])

    credentials = None
    def operator(action, request=None):
        output = subprocess.check_output([binary("myrmeon-control"), "credentials", action],
                                         input=json.dumps(request).encode() if request else b"", env=children.env)
        assert not any(secret.encode() in output for secret in (credentials or {}).values())
        return json.loads(output)

    try:
        if native:
            cfg.pop("strategy_management")
            root = directory / "local-profile"
            root.mkdir()
            children.env.update(LOCALAPPDATA=str(root), XDG_DATA_HOME=str(root))
            credentials = dict(api_key=str(uuid.uuid4()),
                               api_secret="fixture-" + uuid.uuid4().hex,
                               passphrase="fixture-" + uuid.uuid4().hex,
                               wallet_seed="fixture-" + uuid.uuid4().hex)
            maker = subprocess.check_output([args.eth_python, "-c",
                "import hashlib,sys; from eth_account import Account; print(Account.from_key(hashlib.sha256(sys.stdin.buffer.read()).digest()).address)"],
                input=credentials["wallet_seed"].encode()).decode().strip()
            account = "fixture-" + uuid.uuid4().hex
            cfg["domain"]["account"] = account
            wallet_type = args.wallet_type
            funder = maker
            bind = {}
            if wallet_type != "EOA":
                reference = ("import pathlib,sys; sys.path.insert(0,sys.argv[1]); "
                             "from polymarket_native_peer import reference_wallet; print(reference_wallet(sys.argv[2],sys.argv[3])[0])")
                funder = subprocess.check_output([args.eth_python, "-c", reference, ROOT / "tools", maker, wallet_type], text=True).strip()
                assert funder != maker
                bind["signer_address"] = maker
            signature_type = "POLY_1271" if wallet_type.endswith("_DEPOSIT") else wallet_type
            posted = operator("apply", dict(action="put", command_id=uuid.uuid4().hex,
                account_id=account, expected_revision=0, venue="polymarket", product=PRODUCT,
                environment=mode, account_scope=funder, signature_type=signature_type, credentials=credentials, **bind))
            assert posted["account"]["verification"] == "NOT_TESTED"
            save(directory / "peer.json", {"version": version, "case": name, "negative_risk": market.get("negRisk"),
                 "asset_id": claim["asset_id"], "condition": info["condition"], "managed_credentials": True,
                 "wallet_type": wallet_type, "funder": funder})
            children.start("peer", [args.eth_python, ROOT / "tools/polymarket_native_peer.py", directory], credentials)
            await children.ready("peer")
            peer = read(directory / "peer-ready.json")
            cfg["venue"].update(adapter="POLYMARKET_NATIVE_LOOPBACK", addr=peer["clob"], polygon_rpc_addr=peer["polygon"],
                                credential_ref=account, credential_revision=1,
                                ca_der=str(ROOT / "native/myrmeon-runtime/tests/binance_fixture/ca.der"), timeout_ms=30000, reconciliation_poll_ms=100,
                                claims=[{"market": market, "asset_id": claim["asset_id"], "tick_size": "0.01", "fee_upper_bps": 1000}])
        else:
            venue = read(directory / "venue.json")
            venue.update(**scope, base=scope["instrument"], quote="pUSD", fee_bps=1000)
            save(directory / "venue.json", venue)
            start("venue", "myrmeon-sim-venue")
            await children.ready("venue")
        env = {"PYTHONUTF8": "1", "MYRMEON_MCP_PRINCIPAL": principal, "MYRMEON_MCP_GRANT_FILE": str(directory/"grants.json"),
               "MYRMEON_MCP_APPROVAL_FILE": str(directory/"approvals.json"), "MYRMEON_MCP_STATE_DIR": str(directory/"mcp-state"),
               "MYRMEON_MCP_AUDIT_LOG": str(directory/"mcp.jsonl"), "MYRMEON_MCP_CONTROL_CONFIG": str(directory/"control.json"),
               "MYRMEON_MCP_RESEARCH_CATALOG": str(directory/"catalog.json"), "MYRMEON_MCP_READER_BIN": str(binary("myrmeon-reader")),
               "MYRMEON_MCP_CONTROL_BIN": str(binary("myrmeon-control")), "MYRMEON_MCP_REPLAY_BIN": str(binary("myrmeon-replay")),
               "MYRMEON_MCP_COMPONENTS_BIN": str(args.examples/("list_components"+EXE)),
               "MYRMEON_MCP_VALIDATOR_BIN": str(args.examples/("validate_strategy_manifest"+EXE)),
               "MYRMEON_MCP_LIFECYCLE_READY_WAIT_MS": "10000"}
        async with Client(StdioServerParameters(command=sys.executable, args=[str(HERE/"myrmeon_mcp_server.py")], cwd=str(ROOT), env=env),
                          mode="legacy", read_timeout_seconds=40) as client:
            language = await call(client, "get_strategy_language", {})
            rule = {"id": "buy-once", "when": {"kind": "COMPARE", "left": {"kind": "CASH_FREE"}, "op": "EQ", "right": {"kind": "CONST", "value": "20"}},
                    "action": {"kind": "BUY_FAK_BUDGET", "total_pusd": {"kind": "CONST", "value": "5.5"}, "price_offset_bps": 0}}
            composed = await call(client, "compose_strategy", {"strategy_id": STRATEGY, "strategy_version": "budget-1",
                "execution_scope": scope, "source_bindings": bindings, "component_plan": language["empty_plan"],
                "program": {"schema": "myrmeon-strategy-ir/1", "rules": [rule]}, "decision_triggers": ["BOOK_DELTA"], "order_deadline_ns": DEADLINE})
            save(directory / "composed.json", composed)
            if getattr(args, "strategy_language", None) in ("RUST", "PYTHON", "RUST_PROCESS") or name=="roundtrip":
                assert native
                examples = str(ROOT / "examples" / "custom-strategy")
                if examples not in sys.path:
                    sys.path.insert(0, examples)
                from contract import rules_for
                language_id = args.strategy_language
                callback = language_id == "PYTHON"
                external_rust = language_id == "RUST_PROCESS"
                process_digest = None
                if callback or external_rust:
                    from research.prepare_paper_callback import prepare
                    if external_rust:
                        staged = prepare(root, args.rust_process, language="RUST_PROCESS")
                        process_digest = staged["source_sha256"]
                        (root/"python-profile.json").rename(root/"operator-profile.json")
                    else:
                        prepare(root, ROOT / "examples/custom-strategy/inventory_target.py")
                        (root/"python-profile.json").unlink()
                        save(root/"operator-profile.json", dict(python=os.environ["MYRMEON_TEST_ISOLATED_PYTHON"]))
                    children.env["MYRMEON_OPERATOR_ROOT"]=str(root)
                def compile_native(spec):
                    return json.loads(subprocess.check_output([binary("myrmeon-replay"), "--research"],
                                      input=json.dumps(spec).encode(),timeout=15))
                registry = compile_native(dict(action="rust_functions"))
                if language_id=="graph":
                    rules=[rule,dict(id="exit",when=dict(kind="AND",items=[
                        dict(kind="COMPARE",op="GT",left=dict(kind="BASE_FREE"),right=dict(kind="CONST",value="0")),
                        dict(kind="COMPARE",op="GE",left=dict(kind="BEST_BID"),right=dict(kind="CONST",value="0.60"))]),
                        action=dict(kind="PLACE_NATIVE",side="SELL",quantity=dict(kind="BASE_FREE"),
                                    price=dict(kind="BEST_BID"),native_order=dict(order_type="FAK")))]
                else:
                    rules = rules_for(language_id, registry, rule["action"], python_worker=callback,
                                      process_sha256=process_digest)
                spec = dict(action="compose", strategy_id=STRATEGY, strategy_version="budget-1",
                    execution_scope=scope, source_bindings=bindings, component_plan=language["empty_plan"],
                    program=dict(schema="myrmeon-strategy-ir/1",rules=rules),
                    decision_triggers=["BOOK_DELTA"],order_deadline_ns=DEADLINE)
                if callback:spec["python_worker"]=True
                if external_rust:spec["rust_worker"]=True
                composed=compile_native(spec)
                assert composed["ok"],composed.get("validation")
                save(directory/"custom-composed.json",composed)
            req = composed["request"]
            assert "PREDICTION_BUDGET_BUY" in req["manifest"]["authorized_capabilities"]
            digest = next(r["sha256"] for r in composed["validation"]["digests"]["values"] if r["name"] == "manifest")
            grant = {"schema": "myrmeon-strategy-execution-authorization/1", "authorization_ref": "controlled-quote-budget",
                     "strategy_id": STRATEGY, "strategy_version": "budget-1", "manifest_digest": digest, "max_order_deadline_ns": DEADLINE, "auth_generation": 1}
            if native:
                cfg["execution_authorizations"] = [grant]
            save(directory / "service.json", cfg)
            start("journal", "myrmeon-journal")
            await children.ready("journal")
            start("service", "myrmeon-trading-service")
            await children.ready("service")
            if native:
                accounts = operator("status")["accounts"]
                assert accounts == operator("status")["accounts"] and len(accounts) == 1
                assert accounts[0]["verification"] == "CONTROLLED_ACCOUNT_VERIFIED"
                assert accounts[0]["revision"] == 1 and not accounts[0]["live_enabled"]
                listing = await client.list_tools()
                assert all("credential" not in tool.name for tool in listing.tools)
            reader = read(directory / "reader.json")
            reader.update(venue="polymarket", instrument=scope["instrument"], polymarket_market=market, authorized_scope="data:public:polymarket",
                          wire_protocol="polymarket", publish_depth=1, interval_ms=90)
            save(directory / "reader.json", reader)
            if native:
                worker = {**scope, "strategy_id": STRATEGY, "service_addr": cfg["bind"], "boot_file": cfg["boot_file"], "token": cfg["token"],
                          "logical_run": uid, "mode": mode, "manifest": req["manifest"], "program": req["program"],
                          "state_path": str(directory/"worker-state.json"), "log_path": str(directory/"worker.jsonl"),
                          "ready_file": str(directory/"worker-ready.json")}
                save(directory / "worker.json", worker)
                start("worker", "myrmeon-strategy-worker")
                await children.ready("worker")
            replay_input(directory / "wire.jsonl", claim["asset_id"], info["condition"],name=="roundtrip")
            start("reader", "myrmeon-reader")
            await children.ready("reader")
            if not native:
                approval = {"approval_ref": "pm-paper-only", "action": "submit_strategy_plan", "scope": "deploy", "mode": "PAPER",
                            "approved_by": "local-fixture-operator", "principal": principal, "risk_domain": uid, "lane_scope": lane,
                            "expires_at_ns": time.time_ns()+200_000_000_000, "digest": composed["validation"]["validation_digest"], "deadline_authorization": grant}
                save(directory/"approvals.json", {"schema": "myrmeon-mcp-approvals/1", "approvals": [approval]})
                submitted = await call(client, "submit_strategy_plan", {"request":req,"command_id":"install-pm-budget","approval_ref":approval["approval_ref"]})
                save(directory / "sdk-install.json", submitted)
            else:
                if name == "crash-before-response":
                    await until(lambda: any("post" in x for x in read_lines(directory/"peer.jsonl")), "independent POST receipt")
                    def durable_install():
                        ev=events()
                        return ev if any(x["type"]=="ORDER_INSTALLED" for x in ev) else None
                    before=await until(durable_install,"durable local order")
                    assert not any(x["type"] in ("ORDER_ACKNOWLEDGED","FILL_APPLIED","ORDER_TERMINAL") for x in before)
                    save(directory/"journal-before-crash.json",before)
                    for role in ("worker","reader","service"):
                        proc=children.procs[role]
                        proc.kill()
                        proc.wait(timeout=5)
                    (directory/"first-service-exited").touch()
                    (directory/"service-ready.json").unlink()
                    start("service","myrmeon-trading-service")
                    await children.ready("service")
                    before=events()
                    assert not any(x["type"]=="FILL_APPLIED" for x in before)
                    save(directory/"journal-before-finality.json",before)
                    (directory/"allow-finality").touch()
                else:
                    await until(lambda: any(x.get("method") == "eth_getBlockByNumber" and x["params"][0] == "finalized" for x in read_lines(directory/"peer.jsonl")), "CLOB match before finality")
                    def acked():
                        rows = events()
                        return rows if any(e["type"] == "ORDER_ACKNOWLEDGED" for e in rows) else None
                    before = await until(acked, "durable acknowledgement")
                    save(directory/"journal-before-finality.json", before)
                    assert not any(e["type"] in ("FILL_APPLIED","ORDER_TERMINAL") for e in before)
                    if name == "partial-lost-response":
                        assert any(e["payload"].get("state") == "UNKNOWN" for e in before)
                    (directory/"allow-finality").touch()
            def settled():
                rows = events()
                if any(r["type"] == "FILL_APPLIED" for r in rows):
                    if not native or any(r["type"] == "ORDER_TERMINAL" for r in rows):
                        return rows
            rows = await until(settled, "durable financial settlement")
            save(directory/"journal-financial-events.json", rows)
            fills = [r for r in rows if r["type"] == "FILL_APPLIED"]
            assert len(fills) == 1, [(f["stream_epoch"], f["payload"]["qty"], f["payload"]["fee"],f["payload"].get("native_trade_id")) for f in fills]
            fill = fills[0]["payload"]
            principal_value = Decimal("3") if name=="partial-lost-response" else Decimal("5")
            qty = Decimal("12") if name=="partial-lost-response" else Decimal("20") if native else Decimal("10")
            fee = Decimal(".12") if name=="partial-lost-response" else Decimal(".2") if native else Decimal(".25")
            assert Decimal(fill["qty"]) == qty and Decimal(fill["report"]["gross_quote"]) == principal_value and Decimal(fill["fee"]) == fee, fill
            result = {"case":name, "mode":mode, "market_id":info["id"], "protocol":version, "instrument":scope["instrument"],
                      "manifest":digest, "qty":str(qty), "principal_pusd":str(principal_value), "fee_pusd":str(fee),
                      "opening_pusd":"20", "event_ids":[r["event_id"] for r in fills], "processes":{r:p.pid for r,p in children.procs.items()}}
            if native:
                terminal = next(r["payload"] for r in rows if r["type"] == "ORDER_TERMINAL")
                assert terminal["state"] == ("CANCELED" if name=="partial-lost-response" else "FILLED"),terminal
                witness = read_lines(directory/"peer.jsonl")
                auth = "EOA_L1" if wallet_type == "EOA" else "CLOB_SIGNER_L2"
                assert {r["authentication"] for r in witness if "authentication" in r} == {auth, "ACCOUNT_L2"}
                result["wallet_type"] = wallet_type
                result["signer_and_funder_distinct"] = funder != maker
                result["official_sdk_wire_comparison"] = wallet_type != "EOA"
                assert len([r for r in witness if "post" in r]) == 1 and all("error" not in r for r in witness)
                post = next(r["post"] for r in witness if "post" in r)
                assert fills[0]["order_ref"] == post["metadata"][2:] and fill["native_trade_id"] == "137:"+post["tx"]+":5"
                assert Decimal(terminal["released"]) == Decimal("5.5")-principal_value-fee
                def account_settled():
                    path=directory/"worker-state.json"
                    if path.is_file():
                        account=read(path)["account"]
                        if Decimal(account["base_free"]) == qty and Decimal(account["cash_free"]) == Decimal(20)-principal_value-fee:
                            return account
                if name=="crash-before-response":
                    status=read(directory/"service-status.json")
                    assert status["gateway_stopped"] and status["send_control"] in ("PARENT_STOP","AWAITING_SEND_GRANT","UNKNOWN_CONTROL")
                    assert fills[0]["stream_epoch"]==2
                    result.update(recovery_epoch=2, send_control=status["send_control"],gateway_stopped=status["gateway_stopped"],
                                  recovered_claim_qty=fill["qty"],native_settlement=fill["settlement"])
                    account={"cash_free":None,"base_free":None}
                else:
                    account=await until(account_settled,"Worker independently observing settled balances")
                if name=="roundtrip":
                    def flat():
                        a=read(directory/"worker-state.json")["account"]
                        return a if Decimal(a["base_free"])==0 and Decimal(a["cash_free"])==Decimal("26.60") else None
                    account=await until(flat,"confirmed sale at 0.60",seconds=15)
                    def both_closed():
                        rows=events()
                        status=read(directory/"service-status.json")
                        r=status["responsibilities"]
                        if (status["fills"]==2 and not status["open_orders"] and not r["position_count"]
                                and not r["reserved"] and r["journal_durable"]==r["economic_sequence"]):
                            return rows
                    final=await until(both_closed,"both orders durable and flat")
                    both=[r for r in final if r["type"]=="FILL_APPLIED"]
                    assert len(both)==2 and len({r["order_ref"] for r in both})==2
                    sale=both[1]["payload"]
                    assert Decimal(sale["qty"])==20 and Decimal(sale["report"]["gross_quote"])==12
                    assert Decimal(sale["fee"])==Decimal("0.20")
                    witness=read_lines(directory/"peer.jsonl")
                    assert [r["wire"]["side"] for r in witness if "post" in r]==["BUY","SELL"]
                    terminal_refs={e["order_ref"] for e in final if e["type"]=="ORDER_TERMINAL"}
                    assert terminal_refs=={f["order_ref"] for f in both},[e["type"] for e in final[-15:]]
                    assert not any("error" in r for r in witness)
                result.update(status=terminal["state"],released_pusd=terminal["released"],post_count=1,order_hash=post["id"],
                              unfinalized_fill_count=0, closing_pusd=account["cash_free"],closing_shares=account["base_free"], signed_metadata=post["metadata"],
                              managed_credentials=True, independent_l1_l2=wallet_type == "EOA",
                              independent_wallet_authority=wallet_type != "EOA", sdk_credentials_export=False,
                              live_private="NOT_AUTHORIZED")
            else:
                views={}
                for section in ("assets","fills","orders","positions","fees"):
                    views[section]=(await call(client,"get_paper_strategy",{"strategy_id":STRATEGY,"section":section}))["data"]
                save(directory/"sdk-financial-views.json",views)
                assert all(r["product"]==PRODUCT for r in views["positions"]) and Decimal(views["fills"][0]["gross_quote"])==principal_value
                balances={r["asset"]:r for r in views["assets"]["balances"]}
                assert Decimal(balances["pUSD"]["free"])==Decimal(20)-principal_value-fee and Decimal(balances[scope["instrument"]]["free"])==qty
                assert all(Decimal(b["reserved"])==0 for b in balances.values())
                result.update(status=views["orders"][0]["state"],fees=views["fees"],closing_pusd=balances["pUSD"]["free"],closing_shares=balances[scope["instrument"]]["free"])
                # Replay the same archived Reader messages against the same budget strategy.
                def archived():
                    from myrmeon_raw_io import raw_text
                    if not list((directory/"raw").glob("raw-market*.jsonl*")):return None
                    feed=[]
                    with raw_text(directory/"raw") as archive:
                        lines = archive.readlines()
                    for line in lines:
                        try: row=json.loads(line)
                        except ValueError:break
                        if row.get("event"):feed.append(row["event"])
                        if len(feed)==12: return feed
                archive=await until(archived,"12 archived Reader events")
                catalog=read(directory/"catalog.json")
                target={"id":"controlled-claim","execution_scope":scope,"domain":cfg["domain"],"base":cfg["base"],"quote":"pUSD","fee_bps":1000,
                        "balances":cfg["balances"],"allocation":{"asset":"pUSD","amount":"20"},"max_events":20000}
                catalog["targets"].append(target)
                selected=[]
                for b in bindings:
                    group=[e for e in archive if e["binding"]["alias"]==b["alias"]]
                    path=directory/(b["alias"]+".jsonl")
                    path.write_text("".join(json.dumps(e)+chr(10) for e in group),encoding="utf-8")
                    dataset="recorded-"+b["channel"].lower()
                    catalog["datasets"].append({"id":dataset,"path":str(path),"binding":b,"feed":{"format":"NORMALIZED_MARKET_EVENT_JSONL",
                                                "provenance":group[0]["provenance"],"rules_version":group[0]["rules_version"]}})
                    selected.append({"dataset_id":dataset,"alias":b["alias"]})
                save(directory/"catalog.json",catalog)
                task=(await call(client,"submit_backtest",{"command_id":"pm-reader-history","request":req,"datasets":selected,"target_id":target["id"]}))["task"]
                for _ in range(250):
                    task=(await call(client,"get_task",{"task_id":task["task_id"]}))["task"]
                    if task["state"] not in ("QUEUED","RUNNING"):break
                    await asyncio.sleep(.05)
                assert task["outcome_status"]=="COMPLETE",task
                comparisons={}
                for field in ("fills_log","ledger"):
                    v=await call(client,"read_backtest_result",{"task_id":task["task_id"],"field":field,"limit":95000})
                    comparisons[field]=v["result"]
                save(directory/"sdk-replayed-financial-result.json",comparisons)
                replay_fill=comparisons["fills_log"]
                assert len(replay_fill)==1 and all(Decimal(replay_fill[0][k])==n for k,n in (("qty",qty),("fee",fee),("gross_quote",principal_value)))
                actual={r["asset"]:(Decimal(r["free"]), Decimal(r["reserved"])) for r in comparisons["ledger"]["strategies"][0]["balances"]}
                assert actual=={k:(Decimal(v["free"]), Decimal(v["reserved"])) for k,v in balances.items()}
                result.update(backtest_task=task["task_id"],backtest_recorded_events=len(archive),backtest_same_balances=True)
            if name=="roundtrip":
                result.update(post_count=2,fee_pusd="0.40",status="FLAT")
            if credentials:
                children.close()
                hits = [path.name for path in directory.rglob("*") if path.is_file() and
                        (os.name == "nt" or path.name != "catalogue.sec") and
                        any(secret.encode() in path.read_bytes() for secret in credentials.values())]
                assert not hits, hits
                result["plain_canary_hits"] = hits
            save(directory/"result.json",result)
            return result
    finally:
        children.close()
        db.close()


async def main(args):
    args.out.mkdir(parents=True, exist_ok=False)
    results=[]
    for version, name in [("v1","full"), ("v2","partial-lost-response"), ("v2","crash-before-response"), ("v2","paper")]:
        if args.rust_process and name == "paper":
            continue
        if not args.case or args.case == name:
            results.append(await case(args,version,name))
    from importlib.metadata import version
    binaries={path.name:hashlib.sha256(path.read_bytes()).hexdigest() for path in args.bin_dir.glob("myrmeon-*"+EXE) if path.is_file() and path.suffix==EXE}
    save(args.out/"result.json",{"sdk":version("mcp"),"binary_sha256":binaries,"cases":results})
    print(json.dumps(results))


if __name__=="__main__":
    p=argparse.ArgumentParser()
    for k in ("out","bin-dir","examples","pg-config","eth-python","market-data"):
        p.add_argument("--"+k,type=Path,required=True)
    p.add_argument("--case",choices=("full","partial-lost-response","crash-before-response","paper"))
    p.add_argument("--rust-process",type=Path,help="Use the standalone inventory_target fixture in controlled native cases")
    p.add_argument("--pg-libraries",type=Path)
    p.add_argument("--wallet-type", choices=("EOA", "POLY_PROXY", "GNOSIS_SAFE", "UUPS_DEPOSIT", "BEACON_DEPOSIT"), default="EOA")
    a=p.parse_args()
    if not __debug__:
        p.error("Run without -O. This fixture requires assertions.")
    if a.rust_process:
        if a.case == "paper":
            p.error("Use check_strategy_paper.py for standalone Rust Paper validation")
        a.strategy_language = "RUST_PROCESS"
    if a.pg_libraries:
        sys.path.insert(0,str(a.pg_libraries))
    asyncio.run(main(a))
