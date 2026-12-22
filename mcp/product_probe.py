"""Exercise the local product via the official SDK and isolated native Paper processes.

Usage: python product_probe.py --bin-dir BIN --pg-config LOCAL_JOURNAL_CONFIG --out NEW_DIRECTORY
Only the pg block of the specified local test Journal config is used. All other authority,
strategy identities, loopback ports, archives, IPC secrets and Paper state are generated
inside the isolated run. The probe writes the external synthetic approvals in operator role.
"""
import argparse
import asyncio
import hashlib
import base64
from decimal import Decimal
from importlib.metadata import version
import json
import os
import secrets
import socket
import subprocess
import sys
import time
from pathlib import Path

from paper_delivery_probe import DeliveryRelay
from myrmeon_mcp_proc import pid_alive

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
EXE = ".exe" if os.name == "nt" else ""


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp=path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value,sort_keys=True,ensure_ascii=False),encoding="utf-8")
    tmp.replace(path)


def address():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return "127.0.0.1:"+str(sock.getsockname()[1])


async def confirm_stopped_worker(pid, reply, timeout_s=10.0):
    """Verify the managed child's exit independently of a transport STOP receipt."""
    assert isinstance(pid, int) and not isinstance(pid, bool) and pid > 0, pid
    assert reply["durable_ack"], reply
    assert reply["worker_session_detached"] and reply["worker_transport_closed"], reply
    # A detached session is not proof of OS process exit. Preserve that distinction
    # even if a later implementation can confirm an already-reaped child in ACK.
    assert reply["worker_stopped"] == reply["worker_exit_confirmed"], reply
    deadline = time.monotonic() + timeout_s
    while pid_alive(pid):
        if time.monotonic() >= deadline:
            raise AssertionError(f"STOP closed transport but Worker {pid} did not exit")
        await asyncio.sleep(0.02)
    return {"pid": pid, "exit_observed": True,
            "exit_confirmed_in_ack": reply["worker_exit_confirmed"]}


def setup(args):
    out=args.out.resolve()
    out.mkdir(parents=True,exist_ok=False)
    pg=json.loads(args.pg_config.read_text(encoding="utf-8-sig"))["pg"]
    if pg.get("host") not in ("localhost","127.0.0.1","::1"):
        raise ValueError("An isolated loopback PostgreSQL configuration is required")
    venue,journal,service=(address() for _ in range(3))
    tok,ctl=secrets.token_hex(24),secrets.token_hex(24)
    uid="paper-"+secrets.token_hex(7)
    boot=out/"boot.txt";boot.write_text(uid,encoding="ascii")
    common={"token":tok,"boot_file":str(boot),"timeline":"product-reader-history"}
    scope="binance-spot-BTCUSDT";strategy="research-spot"
    principal="controlled-strategy-manager"; ids=[strategy,"unrelated-spot"]
    save(out/"journal.json",{**common,"bind":journal,"pg":pg,"max_received":200000,"state_dir":str(out/"journal"),"ready_file":str(out/"journal-ready.json")})
    save(out/"venue.json",{**common,"bind":venue,"venue":"binance-spot","account":uid,"instrument":"BTCUSDT","base":"BTC","quote":"USDT","fee_bps":10,"base_liquidity":"1000","quote_liquidity":"1000000","controlled_unknown_target_file":str(out/"unknown-target.json"),"tape_path":str(out/"venue-tape.jsonl"),"ready_file":str(out/"venue-ready.json")})
    save(out/"service.json",{**common,"bind":service,"control_token":ctl,"domain":{"account":uid,"domain_id":uid,"risk_domain":uid,"instrument":"BTCUSDT","venue":"binance-spot","product":"SPOT"},
         "rate_capacity":1000,"rate_refill_per_second":1000,"base":"BTC","quote":"USDT","fee_bps":10,"logical_run":uid,"mode":"PAPER","client_namespace":uid,"order_deadline_ns":5_000_000_000,
         "risk_contract_version":"risk/1","limits":{"max_order_notional":"2000","min_order_notional":"0.01","max_in_flight_notional":"10000","max_open_orders":32,"price_band_bps":500},
         "capital":{"cap":"5000","policy":"FIXED_CAPITAL"},"balances":{"BTC":"0","USDT":"10000"},"allocations":[{"strategy":tag,"asset":"USDT","amount":"2500"} for tag in ids],"inventory":[],
         "journal":{"addr":journal,"token":tok},"venue":{"addr":venue,"token":tok},"ready_file":str(out/"service-ready.json"),"status_file":str(out/"service-status.json"),"stop_file":str(out/"stop.json"),"allow_auto_recovery":True,"recovery":{"approval_file":str(out/"recovery-approvals.json")},
         "strategy_management":{"principal":principal,"managed_strategies":ids,"approvals_file":str(out/"approvals.json")}})
    save(out/"control.json",{**common,"control_addr":service,"control_token":ctl,"scope":scope,"mode":"PAPER","principal":principal})
    last_id=100
    start=int(time.time()*1000)
    with (out/"wire.jsonl").open("w",encoding="utf-8") as wire:
        wire.write(json.dumps({"lastUpdateId":100,"bids":[["100","50"],["99","30"]],"asks":[["101","50"],["102","50"]]})+"\n")
        for i in range(1,6500):
            wire.write(json.dumps({"e":"depthUpdate","E":start+i*20,"s":"BTCUSDT","U":last_id+i,"u":last_id+i,"b":[["100","50"]],"a":[["101","50"]]})+"\n")
    save(out/"reader.json",{**common,"service_addr":service,"venue":"binance-spot","instrument":"BTCUSDT","dataset":str(out/"wire.jsonl"),"interval_ms":20,"loop":False,"limit":0,"feed_mode":"wire","wire_protocol":"binance-spot","publish_depth":2,
                           "authorized_scope":"data:controlled:read","ready_file":str(out/"reader-ready.json"),"raw_dir":str(out/"raw")})
    save(out/"grants.json",{"schema":"myrmeon-mcp-grants/1","principal":principal,"grants":[{"grant_id":uid,"scopes":["research","data","deploy","control"],"expires_at_ns":time.time_ns()+3600_000_000_000}]})
    save(out/"approvals.json",{"schema":"myrmeon-mcp-approvals/1","approvals":[]})
    cat=json.loads((HERE/"research-catalog.json").read_text(encoding="utf-8-sig"))
    for row in cat["datasets"]:
        row["path"]=str((HERE/row["path"]).resolve())
    save(out/"catalog.json",cat)
    return out,uid,principal


async def probe(args):
    from mcp import Client, StdioServerParameters
    out,uid,principal=setup(args)
    relay=DeliveryRelay(json.loads((out/"venue.json").read_text(encoding="utf-8")))
    service_config=json.loads((out/"service.json").read_text(encoding="utf-8"))
    service_config["venue"]["addr"]=await relay.start()
    save(out/"service.json",service_config)
    bin_dir=args.bin_dir.resolve()
    exdir=(args.example_dir or (bin_dir/"examples")).resolve()
    env={"PYTHONUTF8":"1","MYRMEON_MCP_PRINCIPAL":principal,"MYRMEON_MCP_GRANT_FILE":str(out/"grants.json"),"MYRMEON_MCP_APPROVAL_FILE":str(out/"approvals.json"),
         "MYRMEON_MCP_STATE_DIR":str(out/"mcp-state"),"MYRMEON_MCP_AUDIT_LOG":str(out/"audit.jsonl"),"MYRMEON_MCP_CONTROL_CONFIG":str(out/"control.json"),
         "MYRMEON_MCP_RESEARCH_CATALOG":str(out/"catalog.json"),"MYRMEON_MCP_READER_BIN":str(bin_dir/("myrmeon-reader"+EXE)),
         "MYRMEON_MCP_CONTROL_BIN":str(bin_dir/("myrmeon-control"+EXE)),"MYRMEON_MCP_REPLAY_BIN":str(bin_dir/("myrmeon-replay"+EXE)),"MYRMEON_MCP_COMPONENTS_BIN":str(exdir/("list_components"+EXE)),
         "MYRMEON_MCP_VALIDATOR_BIN":str(exdir/("validate_strategy_manifest"+EXE)),"MYRMEON_MCP_LIFECYCLE_READY_WAIT_MS":"10000"}
    params=StdioServerParameters(command=sys.executable,args=[str(HERE/"myrmeon_mcp_server.py")],cwd=str(ROOT),env=env)
    processes=[];checks={"sdk":version("mcp"),"python":sys.version.split()[0],"binary_sha256":{
        p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in [*(bin_dir/(name+EXE) for name in
        ("myrmeon-control","myrmeon-strategy-worker","myrmeon-replay","myrmeon-sim-venue","myrmeon-trading-service","myrmeon-reader","myrmeon-journal")),
        *(exdir/(name+EXE) for name in ("list_components","validate_strategy_manifest"))]}};approvals=[];pids={}
    async def call(client,name,args,ok=True):
        result=await client.call_tool(name,args)
        doc=result.structured_content
        if ok and (not doc or result.is_error or doc.get("ok") is not True):
            summary=(doc or {}).get("validation",{}).get("errors") or (doc or {}).get("detail") or (doc or {}).get("error") or doc
            raise AssertionError(f"{name}: {json.dumps(summary,ensure_ascii=False)[:2000]}")
        if not ok and not result.is_error:
            raise AssertionError(name+" expected a refusal")
        return doc
    async def run_history(client,command,expected="COMPLETE"):
        submitted=await call(client,"submit_backtest",command)
        tid=submitted["task"]["task_id"]
        for _ in range(150):
            task=(await call(client,"get_task",{"task_id":tid}))["task"]
            if task["state"] not in ("QUEUED","RUNNING"):break
            await asyncio.sleep(.08)
        if task["outcome_status"]!=expected:
            raise AssertionError(f"{command['command_id']}: {task['state']} {task['outcome_status']} {task.get('detail')}")
        fields=await call(client,"read_backtest_result",{"task_id":tid,"limit":400})
        return tid,task,fields
    async def reassemble(client,tid,field):
        first=await call(client,"read_backtest_result",{"task_id":tid,"field":field,"limit":300})
        if "result" in first:return first["result"]
        chunks=[base64.b64decode(first["base64"])]
        offset=first["next_offset"]
        while offset is not None:
            page=await call(client,"read_backtest_result",{"task_id":tid,"field":field,"offset":offset,"limit":98000})
            if page["sha256"]!=first["sha256"]:raise AssertionError("report bytes changed across pages")
            chunks.append(base64.b64decode(page["base64"]));offset=page["next_offset"]
        data=b"".join(chunks)
        assert hashlib.sha256(data).hexdigest()==first["sha256"]
        return json.loads(data)
    def bind_reader_history():
        from myrmeon_raw_io import raw_text
        by_alias={}
        with raw_text(out/"raw") as archive:
            for line in archive:
                try: envelope=json.loads(line)
                except ValueError:break
                event=envelope.get("event")
                if not event:continue
                alias=event["binding"]["alias"]
                if alias in ("spot-book-snapshot","spot-book"):
                    assert envelope["event_digest"]==event["digest"]
                    by_alias.setdefault(alias,[]).append(event)
                if len(by_alias.get("spot-book",[]))>=24:break
        snapshots=by_alias.get("spot-book-snapshot",[])
        deltas=by_alias.get("spot-book",[])
        if len(snapshots)!=1 or len(deltas)<10:return None
        seq=[e["source_sequence"] for e in snapshots+deltas]
        assert seq==list(range(seq[0],seq[-1]+1))
        cat=json.loads((out/"catalog.json").read_text(encoding="utf-8"))
        selections=[]
        bindings=[]
        for alias,events in (("spot-book-snapshot",snapshots),("spot-book",deltas)):
            path=out/(alias+"-recorded.jsonl")
            path.write_text("".join(json.dumps(e,separators=(",",":"))+chr(10) for e in events),encoding="utf-8")
            event=events[0]
            binding={**event["binding"],"required_depth":1,"required_fields":["bids","asks","best_bid","best_ask"]}
            cat["datasets"].append({"id":"recorded-"+alias,"path":str(path),"binding":binding,
                "feed":{"format":"NORMALIZED_MARKET_EVENT_JSONL","provenance":event["provenance"],"rules_version":event["rules_version"]}})
            selections.append({"dataset_id":"recorded-"+alias,"alias":alias})
            bindings.append(binding)
        gap_path=out/"recorded-delta-gap.jsonl"
        gap_path.write_text("".join(json.dumps(e,separators=(",",":"))+chr(10) for e in deltas[1:]),encoding="utf-8")
        cat["datasets"].append({**cat["datasets"][-1],"id":"recorded-delta-gap","path":str(gap_path)})
        save(out/"catalog.json",cat)
        return bindings,selections,deltas
    def component_plan(period,evolved=False):
        bind=lambda port,field:{"port":port,"source":{"kind":"SOURCE_FIELD","alias":"spot-book","field":field}}
        nodes=[{"instance_id":"trend","component_id":"ema.standard","semantic_version":"1","inputs":[bind("in","best_bid")],"parameters":{"period":period}}]
        if evolved:nodes.append({"instance_id":"width","component_id":"spread","semantic_version":"1","inputs":[bind("bid","best_bid"),bind("ask","best_ask")],"parameters":{}})
        return {"plan_id":"observed-v"+("2" if evolved else "1"),"max_nodes":8,"max_depth":4,"instances":nodes,"edges":[]}
    def approve(doc,generation,revision=None,stop=None,overrides=None):
        validation=doc["validation"]
        digest=next(r["sha256"] for r in validation["digests"]["values"] if r["name"]=="manifest")
        manifest=doc["request"]["manifest"];ref="paper-"+secrets.token_hex(12)
        row={"approval_ref":ref,"scope":"deploy","action":"submit_strategy_plan","approved_by":"external-test-parent","mode":"PAPER","principal":principal,
             "risk_domain":uid,"lane_scope":"binance-spot-BTCUSDT","expires_at_ns":time.time_ns()+300_000_000_000,"digest":validation["validation_digest"],
             "deadline_authorization":{"schema":"myrmeon-strategy-execution-authorization/1","authorization_ref":"paper-test-window","strategy_id":manifest["strategy_id"],"strategy_version":manifest["strategy_version"],
                                      "manifest_digest":digest,"max_order_deadline_ns":3_000_000_000,"auth_generation":generation}}
        if revision:
            row.update(replaces_validation_digest=revision,releases_stop_command_id=stop)
        if overrides:row.update(overrides)
        approvals.append(row);save(out/"approvals.json",{"schema":"myrmeon-mcp-approvals/1","approvals":approvals})
        return ref
    try:
        with (out/"backtest-service.log").open("wb") as log:
            owner = subprocess.Popen([sys.executable, str(HERE/"myrmeon_mcp_server.py"), "--backtest-service"],
                                     stdin=subprocess.DEVNULL, stdout=log, stderr=log, cwd=ROOT, env={**os.environ, **env})
        processes.append(owner)
        pids["backtest_service"] = owner.pid
        for role,name in (("venue","myrmeon-sim-venue"),("journal","myrmeon-journal"),("service","myrmeon-trading-service"),("reader","myrmeon-reader")):
            with (out/(role+".log")).open("wb") as log:
                proc=subprocess.Popen([str(bin_dir/(name+EXE)),"--config",str(out/(role+".json"))],stdin=subprocess.DEVNULL,stdout=log,stderr=log)
            processes.append(proc);pids[role]=proc.pid
            end=time.monotonic()+18
            while not (out/(role+"-ready.json")).is_file():
                if proc.poll() is not None or time.monotonic()>=end:raise RuntimeError(role+" not ready; see "+str(out/(role+".log")))
                await asyncio.sleep(.05)
        async with Client(params,mode="legacy",read_timeout_seconds=120) as c:
            assert (await call(c,"get_local_activity",{}))["backtest_service"] == "ONLINE"
            checks["tools"]=[t.name for t in (await c.list_tools()).tools]
            cat=await call(c,"list_datasets",{})
            sources=await call(c,"list_market_sources",{})
            components=await call(c,"list_components",{})
            assert sources["adapter_declaration_check"]["verified"] and any(f["format"]=="NORMALIZED_MARKET_EVENT_JSONL" for f in sources["adapters"]["historical"])
            checks["catalog"]={"components":components["component_count"],"fields":len(sources["known_raw_fields"]),"recorded_datasets":len(cat["datasets"])}
            language=await call(c,"get_strategy_language",{})
            history=await call(c,"read_market_history",{"dataset_id":"b13-perp-funding","limit":2})
            checks["history_rows"]=len(history["rows"])
            quality=await call(c,"get_dataset_quality",{"dataset_id":"b13-spot-book"})
            checks["historical_quality"]=quality["quality"]["status"]
            market=await call(c,"get_market_snapshot",{"alias":"spot-book"})
            if not market["facts"]:raise AssertionError("no actual spot delta from reader")
            binding={**market["facts"][0]["binding"],"required_depth":1}
            checks["reader_sequence"]=market["facts"][0]["source_sequence"]
            status=await call(c,"status",{})
            gen=status["control"]["reply"]["auth_generation"]
            def spec(tag,version,bindings,program,triggers,plan=None):
                return {"strategy_id":tag,"strategy_version":version,"execution_scope":{"venue":"binance-spot","instrument":"BTCUSDT","product":"SPOT"},"source_bindings":bindings,
                        "component_plan":plan or language["empty_plan"],"program":{"schema":"myrmeon-strategy-ir/1","rules":program},"decision_triggers":triggers,"order_deadline_ns":2_000_000_000}
            cross_bindings=[i["binding"] for i in cat["datasets"][:2]]
            cross=await call(c,"compose_strategy",spec("cross-history","v1",cross_bindings,[],["BOOK_SNAPSHOT"]))
            assert cross["validation"]["ok"] and (await call(c,"get_component_plan",{"plan_id":cross["plan_id"]}))["component_plan"]["instances"]==[]
            original_request={"command_id":"new-history-job","request":cross["request"],"datasets":[{"dataset_id":d["dataset_id"],"alias":d["binding"]["alias"]} for d in cat["datasets"][:2]],"target_id":"b13-spot"}
            tid,task,result=await run_history(c,original_request)
            assert "ledger" in result["fields"]
            checks["backtest_report"]={"size":result["size_bytes"],"sha256":result["sha256"],"fields":result["fields"],"outcome":task["outcome_status"]}
            await run_history(c,{**original_request,"command_id":"truncated-history","event_limit":1},"ABORTED")
            await run_history(c,{**original_request,"command_id":"missing-interval","window":{"start_ns":1,"end_ns":2}},"REFUSED")
            await call(c,"submit_backtest",{**original_request,"command_id":"wrong-source","datasets":[{"dataset_id":"b13-perp-funding","alias":d["binding"]["alias"]} for d in cat["datasets"][:2]]},False)
            observed=None
            for _ in range(80):
                observed=bind_reader_history()
                if observed:break
                await asyncio.sleep(.1)
            assert observed is not None,"missing contiguous native Reader recording"
            live_bindings,live_selections,deltas=observed
            checks["same_input"]={"first_sequence":deltas[0]["source_sequence"],"last_sequence":deltas[-1]["source_sequence"],"provenance":deltas[0]["provenance"]}
            rule={"id":"probe-buy","when":{"kind":"COMPARE","left":{"kind":"BASE_FREE"},"op":"EQ","right":{"kind":"CONST","value":"0"}},"action":{"kind":"BUY_IOC","cash_bps":10,"price_offset_bps":10}}
            normal=await call(c,"compose_strategy",spec("research-spot","v1",live_bindings,[rule],["BOOK_DELTA"],component_plan(2)))
            await call(c,"submit_strategy_plan",{"request":normal["request"],"approval_ref":"unknown-external-ref","command_id":"forged-approval"},False)
            current_history={"request":normal["request"],"target_id":"b13-spot","datasets":live_selections}
            v1tid,_,_=await run_history(c,{**current_history,"command_id":"observed-v1-history"})
            checks["v1_replay_manifest"]=await reassemble(c,v1tid,"manifest_digest")
            within={"start_ns":deltas[2]["available_at_ns"],"end_ns":deltas[7]["available_at_ns"]}
            window_tid,_,_=await run_history(c,{**current_history,"command_id":"recorded-window","window":within})
            window=await reassemble(c,window_tid,"research_window")
            # The report separates the requested interval from actual source coverage.
            # A successful task alone does not claim that every source was observed.
            assert window["requested"]==within, window
            assert window["execution"]["first_available_at_ns"]==within["start_ns"], window
            assert window["execution"]["last_available_at_ns"]==within["end_ns"], window
            checks["recorded_window"]={"requested":window["requested"],"execution":window["execution"],
                "all_sources_observed_in_execution":window["all_sources_observed_in_execution"]}
            gap_selections=[{**sel,"dataset_id":"recorded-delta-gap"} if sel["alias"]=="spot-book" else sel for sel in live_selections]
            gap_tid,_,_=await run_history(c,{**current_history,"command_id":"missing-delta","datasets":gap_selections},"REFUSED")
            gap_report=await reassemble(c,gap_tid,"outcome")
            assert "BOOK_DELTA_WITHOUT_CONTIGUOUS_SNAPSHOT" in json.dumps(gap_report),gap_report
            checks["recorded_book_coverage"]={"window":window,"gap_status":"REFUSED","gap":gap_report}
            # Separate SDK processes share one principal's durable command ledger.
            async with Client(params,mode="legacy",read_timeout_seconds=120) as second:
                parallel={**original_request,"command_id":"concurrent-history"}
                pair=await asyncio.gather(call(c,"submit_backtest",parallel),call(second,"submit_backtest",parallel))
                assert pair[0]["task"]["task_id"]==pair[1]["task"]["task_id"] and sorted(x["idempotent_replay"] for x in pair)==[False,True]
            bads={"expired":{"expires_at_ns":0},"foreign":{"principal":"other"},"wrong-domain":{"risk_domain":"unknown-local"},
                  "live":{"mode":"LIVE"},"wrong-digest":{"digest":"0"*64}}
            checks["rejected_authorizations"]={}
            for label,overrides in bads.items():
                bad=approve(normal,gen,overrides=overrides)
                rejected=await call(c,"submit_strategy_plan",{"request":normal["request"],"approval_ref":bad,"command_id":"refuse-"+label},False)
                checks["rejected_authorizations"][label]=[rejected.get("error"),(rejected.get("task") or {}).get("rejection")]
            short=approve(normal,gen)
            approvals[-1]["deadline_authorization"]["max_order_deadline_ns"]=1
            save(out/"approvals.json",{"schema":"myrmeon-mcp-approvals/1","approvals":approvals})
            await call(c,"submit_strategy_plan",{"request":normal["request"],"approval_ref":short,"command_id":"refuse-excess-window"},False)
            limited=out/"only-data.json";save(limited,{"schema":"myrmeon-mcp-grants/1","principal":principal,"grants":[{"grant_id":"only-data","scopes":["data"],"expires_at_ns":time.time_ns()+300_000_000_000}]})
            restricted=StdioServerParameters(command=sys.executable,args=params.args,cwd=str(ROOT),env={**env,"MYRMEON_MCP_GRANT_FILE":str(limited)})
            async with Client(restricted,mode="legacy") as reader_only:
                await call(reader_only,"read_market_history",{"dataset_id":"b13-perp-funding","limit":1})
                await call(reader_only,"get_paper_strategy",{"strategy_id":"research-spot","section":"assets"},False)
                await call(reader_only,"submit_strategy_plan",{"command_id":"data-scope-deploy","request":normal["request"],"approval_ref":short},False)
                await call(reader_only,"request_stop",{"command_id":"data-scope-stop","strategy":"research-spot"},False)
            ref=approve(normal,gen)
            command={"command_id":"start-research-01","request":normal["request"],"approval_ref":ref}
            reply=await call(c,"submit_strategy_plan",command)
            live=(await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]
            assert live["active"] and live["worker_ready"] and live["manifest_digest"]==approvals[-1]["deadline_authorization"]["manifest_digest"],live
            checks["worker_identity"]={k:live[k] for k in ("stage","manifest_digest","generation","install_id","strategy_version","component_versions")}
            replay=await call(c,"submit_strategy_plan",command)
            assert replay["idempotent_replay"] and replay["task"]["task_id"]==reply["task"]["task_id"]
            checks["durable_task"]=reply["task"]["task_id"]
            assert checks["v1_replay_manifest"]==live["manifest_digest"]
            continued=await call(c,"request_paper_activation",{"command_id":"reconfirm-activation","task_id":reply["task"]["task_id"],"approval_ref":ref})
            assert continued["current"]["active"]
            for _ in range(65):
                fills=await call(c,"get_paper_strategy",{"strategy_id":"research-spot","section":"fills"})
                if fills["data"]:break
                await asyncio.sleep(.12)
            assert fills["data"],"Paper venue did not fill"
            checks["first_fill"]=fills["data"][0]
            for section in ("assets","positions","orders","fees","risk","performance","exceptions"):
                view=await call(c,"get_paper_strategy",{"strategy_id":"research-spot","section":section})
                checks["view_"+section]=view["data"]
            # Add an independently authorized strategy; scoped STOP must leave it active.
            other=await call(c,"compose_strategy",spec("unrelated-spot","v1",[binding],[],["BOOK_DELTA"]))
            oref=approve(other,gen)
            await call(c,"submit_strategy_plan",{"command_id":"start-unrelated-01","request":other["request"],"approval_ref":oref})
            other_task=(await call(c,"get_strategy_versions",{"strategy_id":"unrelated-spot"}))["strategies"][0]
            assert other_task["active"]
        # The trading service/Worker outlive the connection and the MCP server.
        async with Client(params,mode="legacy",read_timeout_seconds=120) as c:
            assert (await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]["active"]
            stop_cmd="stop-research-01"
            stop_owner=(await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]
            stopped=await call(c,"request_stop",{"command_id":stop_cmd,"strategy":"research-spot","reason":"controlled completion"})
            assert stopped["strategy_stopped"]
            checks["scoped_stop_worker_exit"]=await confirm_stopped_worker(stop_owner["worker_pid"],stopped["reply"])
            def direct_stop(reason):
                result=subprocess.run([str(bin_dir/("myrmeon-control"+EXE)),"--config",str(out/"control.json"),"--action","stop","--strategy","research-spot",
                                       "--command-id",stop_cmd,"--reason",reason],capture_output=True,check=True,timeout=5)
                return json.loads(result.stdout)
            stop_replay=direct_stop("controlled completion")
            conflict=direct_stop("different payload")
            assert stop_replay["durable_ack"] and stop_replay["memory_effective_ns"]==stopped["reply"]["memory_effective_ns"]
            assert conflict["reason"]=="IDEMPOTENCY_CONFLICT"
            checks["native_stop_replay"]={"same_effective_ns":True,"conflict":conflict["reason"]}
            assert (await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]["stage"]=="STOPPED"
            assert (await call(c,"get_strategy_versions",{"strategy_id":"unrelated-spot"}))["strategies"][0]["active"]
            before={}
            for section in ("assets","positions","orders","fills","fees"):
                before[section]=(await call(c,"get_paper_strategy",{"strategy_id":"research-spot","section":section}))["data"]
            observed_period=3+len(before["fills"])
            assert observed_period>2
            # The observed fee/fill history sets a different window. A second primitive
            # measures spread; all register reads on a decision see the previous step.
            signals={"kind":"COMPARE","left":{"kind":"COMPONENT","instance_id":"width"},"op":"GT","right":{"kind":"CONST","value":"0"}}
            reg={"kind":"STATE","name":"observed_ticks","initial":"0"}
            update={"id":"observe-spread","when":signals,"action":{"kind":"SET_STATE","name":"observed_ticks","value":{"kind":"CALC","op":"ADD","left":reg,"right":{"kind":"CONST","value":"1"}}}}
            target={"id":"target-adjust","when":{"kind":"COMPARE","left":reg,"op":"GE","right":{"kind":"CONST","value":"1"}},
                "action":{"kind":"TARGET_POSITION_IOC","quantity":{"kind":"CONST","value":"0.04"},"price_offset_bps":0}}
            newer=await call(c,"compose_strategy",spec("research-spot","v2",live_bindings,[update,target],["BOOK_DELTA"],component_plan(observed_period,True)))
            v2tid,_,_=await run_history(c,{**current_history,"command_id":"observed-v2-history","request":newer["request"]})
            new_digest=await reassemble(c,v2tid,"manifest_digest")
            economic=await reassemble(c,v2tid,"economic_trace")
            checks["v2_research"]={"task_id":v2tid,"manifest_digest":new_digest,"ema_period":observed_period,
                "program_changed":normal["validation"]["validation_digest"]!=newer["validation"]["validation_digest"],"economic_trace_rows":len(economic)}
            comparison={}
            for version_id,task_id in (("v1",v1tid),("v2",v2tid)):
                comparison[version_id]={field:await reassemble(c,task_id,field) for field in
                    ("source_digests","orders","fills","filled_qty","fee_asset","fees","manifest_digest","market_events")}
            assert comparison["v1"]["source_digests"]==comparison["v2"]["source_digests"]
            checks["research_comparison"]={"hypothesis":"At constant spread a 0.04 BTC position target and a flat-only entry sized from free cash create different traded quantity and fees.",
                "data":"Synthetic Binance-format constant book generated locally, recorded by the native Reader.",
                "sample":checks["same_input"],"versions":comparison}
            stale=await call(c,"submit_strategy_plan",{"command_id":"reuse-old-v2","request":newer["request"],"approval_ref":ref},False)
            assert (await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]["stage"]=="STOPPED"
            fresh=approve(newer,gen,normal["validation"]["validation_digest"],stop_cmd)
            # STOP and v1 state capture have completed; bind the first actual
            # v2 order before forwarding it. Do not select by fill ordinal.
            assert not (out/"unknown-target.json").exists()
            relay.armed=True
            activated=await call(c,"submit_strategy_plan",{"command_id":"approved-version-two","request":newer["request"],"approval_ref":fresh})
            versions=await call(c,"get_strategy_versions",{"strategy_id":"research-spot"})
            assert versions["strategies"][0]["active"] and versions["strategies"][0]["strategy_version"]=="v2" and versions["superseded"][0]["strategy_version"]=="v1",versions
            assert new_digest==versions["strategies"][0]["manifest_digest"]
            after_fills=(await call(c,"get_paper_strategy",{"strategy_id":"research-spot","section":"fills"}))["data"]
            assert {x["fill_digest"] for x in before["fills"]}<={x["fill_digest"] for x in after_fills}
            checks["restart_and_versions"]={"old":"STOPPED","active":"v2","other_scope_active":True,"prior_fills_preserved":len(before["fills"])}
            stale_task=(await call(c,"get_task",{"task_id":checks["durable_task"]}))
            assert stale_task["task"]["state"]=="STOPPED" and stale_task["task"]["current_state_verified"]
            for _ in range(60):
                observed=(await call(c,"get_paper_strategy",{"strategy_id":"research-spot","strategy_version":"v2","section":"decisions","limit":8}))["data"]
                if any("adaptive_state" in r for r in observed):break
                await asyncio.sleep(.1)
            assert any("adaptive_state" in r for r in observed),observed
            checks["decision_observations"]=observed[-5:]
            await asyncio.wait_for(relay.observed.wait(),15)
            client_id=relay.evidence["client_order_id"]
            target_bytes=(out/"unknown-target.json").read_bytes()
            target_binding=json.loads(target_bytes)
            assert target_binding=={"schema":"myrmeon-controlled-unknown-target/1","account":uid,
                                    "client_order_id":client_id,"logical_order_id":relay.evidence["logical_order_id"]}
            assert hashlib.sha256(target_bytes).hexdigest()==relay.evidence["target_binding_sha256"]
            assert all(row["client_order_id"]!=client_id for row in before["orders"])
            assert relay.evidence["received_ns"]<=relay.evidence["target_bound_ns"]<=relay.evidence["forwarded_ns"]
            checks["controlled_unknown_target"]=target_binding
            async def orders_by_id(state):
                for _ in range(100):
                    rows=(await call(c,"get_paper_strategy",{"strategy_id":"research-spot","section":"orders"}))["data"]
                    found=next((o for o in rows if o["client_order_id"]==client_id),None)
                    if found and found["state"]==state:
                        return found
                    await asyncio.sleep(.08)
                raise AssertionError(f"order {client_id} did not reach {state}: {found}")
            async def financial_state():
                result={}
                for section in ("assets","positions","orders","fills","fees"):
                    result[section]=(await call(c,"get_paper_strategy",{"strategy_id":"research-spot","section":section}))["data"]
                return result
            unknown=await orders_by_id("UNKNOWN")
            assert unknown["id"]==relay.evidence["logical_order_id"] and not unknown["venue_order_id"]
            assert Decimal(unknown["reserved_cash"])>0 or Decimal(unknown["reserved_qty"])>0
            assert Decimal(unknown["filled_qty"])==0 and Decimal(unknown["fees"])==0
            await asyncio.wait_for(relay.venue_confirmed.wait(),10)
            assert type(relay.evidence["unknown_sequence"]) is int and relay.evidence["unknown_sequence"] > 0
            assert relay.evidence["report_sequence"] == relay.evidence["unknown_sequence"] + 1
            assert relay.evidence["unknown_reports"][0]["kind"] == "UNKNOWN"
            assert relay.evidence["unknown_reports"][0]["venue_order_id"] == ""
            outside_before=(out/"venue-tape.jsonl").read_text(encoding="utf-8").splitlines()
            assert sum(json.loads(line)["payload"]["client_order_id"]==client_id for line in outside_before)==1
            assert all(f["order_id"]!=unknown["id"] for f in (await financial_state())["fills"])
            unknown_stop_id="stop-with-unknown"
            unknown_stop_owner=(await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]
            attempt_stop=await call(c,"request_stop",{"command_id":unknown_stop_id,"strategy":"research-spot","reason":"controlled delivery unresolved"})
            checks["unknown_stop_worker_exit"]=await confirm_stopped_worker(unknown_stop_owner["worker_pid"],attempt_stop["reply"])
            assert (await call(c,"get_strategy_versions",{"strategy_id":"unrelated-spot"}))["strategies"][0]["active"]
            v3=await call(c,"compose_strategy",spec("research-spot","v3",live_bindings,[],["BOOK_DELTA"],component_plan(observed_period,True)))
            v3tid,_,_=await run_history(c,{**current_history,"command_id":"observed-v3-history","request":v3["request"]})
            v3_digest=await reassemble(c,v3tid,"manifest_digest")
            ref_pending=approve(v3,gen,newer["validation"]["validation_digest"],unknown_stop_id)
            prepared=await call(c,"submit_strategy_plan",{"command_id":"prepare-before-v3","request":v3["request"],"approval_ref":ref_pending,"prepare_only":True})
            pending=(await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]
            assert pending["stage"]=="WORKER_READY" and not pending["active"] and pending["manifest_digest"]==v3_digest,pending
            task_id=prepared["task"]["task_id"]
            refusal=await call(c,"request_paper_activation",{"command_id":"premature-v3","task_id":task_id,"approval_ref":ref_pending},False)
            assert "PREVIOUS_VERSION_OBLIGATIONS_PENDING" in json.dumps(refusal),refusal
            assert relay.evidence["native_order_frames_forwarded"]==1
            held=await orders_by_id("UNKNOWN")
            assert all(held[k]==unknown[k] for k in ("id","reserved_cash","reserved_qty","fees","filled_qty"))
            relay.release.set()
            settled=await orders_by_id("FILLED")
            assert Decimal(settled["reserved_cash"])==0 and Decimal(settled["reserved_qty"])==0
            before_v3=await financial_state()
            late=[f for f in before_v3["fills"] if f["order_id"]==settled["id"]]
            tape=[row for row in (json.loads(ln) for ln in (out/"venue-tape.jsonl").read_text(encoding="utf-8").splitlines()) if row["payload"]["client_order_id"]==client_id]
            assert len(late)==len(tape)==1
            origin=tape[0]["payload"]
            assert all(late[0][k]==origin[k] for k in ("native_trade_id","venue_order_id","qty","price","fee","fee_asset"))
            times=[relay.evidence[key] for key in ("received_ns","forwarded_ns","unknown_sent_ns","native_response_seen_ns","native_response_released_ns")]
            assert times==sorted(times) and relay.evidence["native_order_frames_forwarded"]==1
            assert any(report["native_trade_id"]==origin["native_trade_id"] for report in relay.evidence["venue_reports"])
            assert not relay.errors, relay.errors
            activated=await call(c,"request_paper_activation",{"command_id":"activate-settled-v3","task_id":task_id,"approval_ref":ref_pending})
            v3_active=(await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]
            assert v3_active["active"] and v3_active["manifest_digest"]==v3_digest
            assert before_v3==await financial_state(),"financial state changed on version replacement"
            checks["unknown_late_fill"]={"unknown":unknown,"stopped":True,"replacement_while_unsettled":pending["stage"],"premature_activation":"PREVIOUS_VERSION_OBLIGATIONS_PENDING","same_install_after_settlement":v3_active["install_id"]==pending["install_id"],
                                        "receipt":relay.evidence,"venue_tape_digest":tape[0]["digest"],"settled":settled,"fill":late[0],
                                        "replacement_after_settlement":v3_active["strategy_version"],"v3_manifest_digest":v3_digest,
                                        "unchanged_sections":list(before_v3)}
            global_stop=await call(c,"request_stop",{"command_id":"parent-global-stop","reason":"external parent fence"})
            assert global_stop["reply"]["gateway_stopped"]
            stopped_global=(await call(c,"get_strategy_versions",{"strategy_id":"research-spot"}))["strategies"][0]
            assert not stopped_global["active"]
            await call(c,"request_recovery",{"command_id":"unauthorized-recovery","approval_ref":"invalid-reference"},False)
            recovery="economic-"+secrets.token_hex(10)
            save(out/"recovery-approvals.json",{"schema":"myrmeon-recovery-approval-store/1","approvals":[{"approval_ref":recovery,"scope":"binance-spot-BTCUSDT",
                "mode":"PAPER","risk_domain":uid,"stream_id":"domain:"+uid,"expires_at_ns":time.time_ns()+90_000_000_000,"max_uses":1,"used":0}]})
            recovered=await call(c,"request_recovery",{"command_id":"economic-only","approval_ref":recovery})
            assert recovered["reply"]["status"]=="RECOVERED" and not recovered["reply"]["gateway_resumed"] and not recovered["reply"]["stop_file_removed"]
            await call(c,"request_paper_activation",{"command_id":"must-honor-parent","task_id":task_id,"approval_ref":ref_pending},False)
            checks["parent_stop"]={"stopped":True,"economic_recovered":True,"gateway_resumed":False,"reauthorization":"REFUSED"}
            for tag in ("research-spot","unrelated-spot"):
                await call(c,"request_stop",{"command_id":"final-stop-"+tag,"strategy":tag,"reason":"end of test"})
        checks["production_execution"]=False
    finally:
        for proc in reversed(processes):
            if proc.poll() is None:proc.terminate()
            try:proc.wait(3)
            except subprocess.TimeoutExpired:proc.kill();proc.wait()
        await relay.close()
        save(out/"results.json",{"checks":checks,"processes":pids})
        print(str(out/"results.json"),flush=True)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--bin-dir",type=Path,required=True)
    parser.add_argument("--pg-config",type=Path,required=True)
    parser.add_argument("--example-dir",type=Path)
    parser.add_argument("--out",type=Path,required=True)
    asyncio.run(probe(parser.parse_args()))

