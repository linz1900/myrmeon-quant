"""Isolated native Supervisor + Gateway + HTTPS exchange regression. No public endpoints."""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from decimal import Decimal
from check_strategy_paper import ROOT, EXE, setup, read, save, fixture, write_feed, demo, cli
sys.path.insert(0,str(ROOT/'examples/interval'))
import pg8000.dbapi as pg
from contextlib import contextmanager
from check_strategy_paper import address, verify_flat_account

def bind_manual_operator(svc):
    """Use the current private operator, retaining every synthetic risk ceiling."""
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"].endswith("_NATIVE_LOOPBACK")
    svc["execution_risk"]["manual_operator"] = "private-operator"
    svc["account_policy"] = dict(schema="personal-policy/1",
                                  sources={key: "EXPLICIT" for key in [*svc["limits"], "capital.cap"]})


def fixture_endpoint():
    """Keep a synthetic Service binding stable across two successive fresh clusters."""
    return int(address().split(":")[-1]), secrets.token_hex(20)


@contextmanager
def database(root, pg_bin, *, endpoint=None):
    """Never use an existing database or an ambient PostgreSQL identity."""
    data = root / "cluster"
    passwd = root / "init.pw"
    port, password = endpoint or fixture_endpoint()
    params = dict(host="127.0.0.1", port=int(port), user="fixture",
                  password=password, database="postgres")
    passwd.write_text(params["password"] + "\n", encoding="ascii")
    with (root / "pg.log").open("wb") as log:
        opts = dict(stdout=log, stderr=subprocess.STDOUT, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        subprocess.run([pg_bin / ("initdb"+EXE), "-D", data, "-U", "fixture", "-A", "scram-sha-256",
                        "--pwfile", passwd, "--no-locale", "-E", "UTF8"], check=True, **opts)
        passwd.unlink()
        ctl = pg_bin / ("pg_ctl"+EXE)
        # Use TCP loopback only. A private initdb must not require a system socket directory.
        options = f"-h 127.0.0.1 -p {params['port']}"
        if os.name == "posix":
            options += " -c unix_socket_directories="
        subprocess.run([ctl, "-D", data, "-o", options, "-w", "start"], check=True, **opts)
        try:
            db = pg.connect(**params)
            db.autocommit = True
            db.cursor().execute("CREATE DATABASE interval_test")
            db.close()
            params["database"] = "interval_test"
            save(root/"test.json", dict(pg=params))
            db = pg.connect(**params)
            db.autocommit = True
            try:
                yield db
            finally:
                try:
                    db.close()
                except Exception:
                    pass  # An intentional isolated-database outage invalidates this probe handle.
        finally:
            subprocess.run([ctl, "-D", data, "-m", "fast", "-w", "stop"],check=True, **opts)
TLS=ROOT/'native/myrmeon-runtime/tests/binance_fixture'
sys.path.insert(0,str(TLS))
from peer import NativePeer

MODE='LIVE_CONTROLLED'

SCHEDULES={'TWAP':dict(slices=2),'VWAP':dict(profile=[1,1]),'ICEBERG':{}}

def scheduled(kind):
    enter,exit_rule=demo.declarative_rules()
    enter['action']['quantity']=demo.constant(2)
    clip=dict(kind='EXIT_SLICE',algorithm=dict(kind=kind,**SCHEDULES[kind]),
              start_ns=time.time_ns()-1_000_000_000,deadline_ns=time.time_ns()+60_000_000_000,interval_ns=400_000_000,
              initial='2',lot='1',clip='1',register='last')
    when=dict(kind='AND',items=[exit_rule['when'],cli['compare'](clip,'GT','0')])
    record=dict(id='last',when=when,action=dict(kind='SET_STATE',name='last',
                value=dict(kind='ECONOMIC',field='DECISION_TIME_SECONDS')))
    return [enter,record,demo.target('reduce',when,dict(kind='CALC',op='SUB',left=dict(kind='POSITION'),right=clip))]

def stop_test_supervisor(p):
    if p.poll() is None:
        if os.name=='nt':
            result = subprocess.run([Path(os.environ['SystemRoot'])/'System32/taskkill.exe',
                                     '/PID',str(p.pid),'/T','/F'],stdout=subprocess.DEVNULL)
            if result.returncode and p.poll() is None:
                result.check_returncode()
        else:
            p.terminate()
    p.wait(8)

@contextmanager
def supervised(args,root,product,language,fee_conflict=False,changed_source=False,*, retirement=None, broken_step=False):
    tag=product+'-'+language
    if fee_conflict:tag+='-fee-conflict'
    if broken_step:tag+='-step-failure'
    if changed_source:tag+='-changed'
    out,uid,_=setup(argparse.Namespace(out=root/tag,pg_config=root/'test.json'))
    def binary(name):
        return args.bin_dir/('myrmeon-'+name+EXE)
    profile=out/'isolated'
    profile.mkdir()
    env=dict(os.environ,LOCALAPPDATA=str(profile),XDG_DATA_HOME=str(profile))
    if getattr(args, "private_desk_operator", False):
        # A new, isolated local operator must start outside any delegated context.
        assert args.personal and args.pool_fixture and args.full_desk
        if any(k in env for k in ("MYRMEON_OPERATOR_ROOT", "MYRMEON_AGENT_CONTROL",
                                  "MYRMEON_MCP_CAPITAL_CAPABILITY_FILE")):
            raise RuntimeError("The isolated operator fixture requires a private test process")
    else:
        env["MYRMEON_OPERATOR_ROOT"] = str(profile)
    keys=dict(api_key='fixture-'+secrets.token_hex(8),hmac_secret='fixture-'+secrets.token_hex(24))
    receipts = getattr(args, "scenario", None) in (
        "parallel-receipts", "parallel-receipt-cut", "parallel-receipt-principal", "parallel-receipt-manual",
        "parallel-receipt-manual-cut", "parallel-receipt-revoke")
    if receipts:
        assert product == "SPOT" and MODE == "LIVE_CONTROLLED" and args.private_desk_operator
    account = "synthetic" if receipts else 'fixture-'+uid
    put=dict(action='put',expected_revision=0,command_id=uid,account_id=account,venue='binance',product=product,
             environment=MODE,signature_type='HMAC_SHA256',account_scope='7819' if product=='SPOT' else 'CtrlMargin',credentials=keys)
    def control(*cmd,data=None):
        return json.loads(subprocess.check_output([binary('control'),*cmd],input=json.dumps(data).encode(),env=env,timeout=12))
    assert control('credentials','status')['accounts']==[]
    assert control('credentials','apply',data=put)['account']['verification']=='NOT_TESTED'
    count=3 if language in SCHEDULES else 2
    personal = getattr(args,"personal",False)
    if personal:
        assert retirement and language=="graph" and args.pool_fixture and not args.second_spot
        rules = []
    elif retirement:
        assert not (fee_conflict or changed_source) and language=='graph'
        rules=retirement.rules(product)
    elif language in SCHEDULES:
        rules=scheduled(language)
    elif language=='graph':
        rules=demo.declarative_rules()
    elif language=='RUST':
        rules=demo.custom_rules(language,demo.rust_hash(binary('replay')))
    else:
        from research.prepare_paper_callback import prepare
        staged=prepare(profile,args.rust_process if language=='RUST_PROCESS' else ROOT/'examples/custom-strategy/inventory_target.py',language=language)
        if os.getenv('MYRMEON_TEST_ISOLATED_PYTHON'):
            save(profile/'python-profile.json',dict(python=os.environ['MYRMEON_TEST_ISOLATED_PYTHON']))
        (profile/'python-profile.json').rename(profile/'operator-profile.json')
        rules=demo.custom_rules(language,staged['source_sha256'])
        if broken_step:
            # Bytes and digest are valid. Both fixtures require "size" on their first real event.
            params=rules[0]["action"]["inputs"]
            params["unexpected_size"]=params.pop("size")
        if changed_source:
            (profile/'strategies'/(staged['source_sha256']+('.exe' if language=='RUST_PROCESS' else '.py'))).write_text("# changed bytes")
    scope,binding,base,quote,_=fixture(args,product,rules)
    scope['venue']='binance'
    svc=read(out/'service.json')
    svc.pop('strategy_management')
    svc['domain'].update(scope,account=account)
    svc['limits']['price_band_bps']=10000
    svc.update(base=base,quote=quote,mode=MODE,market_sources=[dict(scope,venue=binding['venue'],authorized_scope=binding['authorized_scope'])],
        balances={'USDT':'10000'})
    if product=='PERP':svc['perp']=dict(initial_margin_bps=2000,maintenance_margin_bps=500)
    if not personal:
        spec=cli['compose']('s',scope,binding,rules)
        spec.update(action='compose')
        if not retirement:
            spec['native_ioc']=True
        if language=='PYTHON':spec['python_worker']=True
        if language=='RUST_PROCESS':spec['rust_worker']=True
        result=json.loads(subprocess.check_output([binary('replay'),'--research'],input=json.dumps(spec).encode()))
        assert result['ok'],result.get('validation')
        req=result['request']
        m=req['manifest']
        assert MODE in m['mode_compat']
        digest=next(d['sha256'] for d in result['validation']['digests']['values'] if d['name']=='manifest')
        svc.update(allocations=[dict(strategy='s',asset='USDT',amount='5000')],
            execution_authorizations=[dict(schema='myrmeon-strategy-execution-authorization/1',strategy_id='s',
            strategy_version='v1',authorization_ref='fixture-grant',manifest_digest=digest,max_order_deadline_ns=5000000000,auth_generation=1)])
        if retirement:
            # Use the same approved-exit policy generator as the private workbench.
            config=dict(service=svc,live_grant=svc['execution_authorizations'][0])
            cli['manual_settings'](config,req,None if getattr(args,'pool_fixture',False) and not getattr(args,'shared_exit',False) else dict(max_attempts=2,interval_ms=100,timeout_ms=45000))
            svc['execution_risk'].update(refresh_ms=5000,valid_ms=15000)
            if retirement.scenario == 'flat':
                svc['recovery'].update(pg=read(root/'test.json')['pg'],venue_tape=str(out/'empty-tape.jsonl'),
                                       account_witness=str(out/'witness.json'))
        worker=dict(scope,strategy_id='s',service_addr=svc['bind'],boot_file=svc['boot_file'],token=svc['token'],
            logical_run=uid,mode=MODE,manifest=m,program=req['program'],engine='component-plan',
            decision_triggers=['BOOK_DELTA'],source_bindings=m['source_bindings'],component_plan=m['calculation_plan'],
            state_path=str(out/'worker-state.json'),log_path=str(out/'worker.jsonl'),ready_file=str(out/'worker-ready.json'))
        save(out/'worker.json',worker)
    period = 1000 if getattr(args, "scenario", None) == "extension-workers" else 250
    reader=dict(read(out/'reader.json'),interval_ms=period,publish_depth=2,instrument='BTCUSDT',venue=binding['venue'])
    reader.update(product=product,report_path=str(out/'reader-report.json'))
    if product=='PERP':reader['wire_protocol']='binance-usdm-perp'
    save(out/'reader.json',reader)
    components={k:dict(program=str(binary(name)),config=str(out/(k+'.json')),log=str(out/(k+'.log')))
        for k,name in dict(journal='journal',reader='reader',worker='strategy-worker',service='trading-service').items()}
    sup=dict(product_lane=True,components=components,scenario=[],work_dir=str(out),boot_file=svc['boot_file'],
        report_path=str(out/'supervisor-report.json'),control_addr=svc['bind'],token=svc['token'],control_token=svc['control_token'],
        mode=MODE,scope=scope['venue']+'-BTCUSDT',shutdown=False)
    if getattr(args,"retry_test",False):
        assert changed_source or broken_step
        sup["auto_restart"]=dict(components=["worker"],backoff_ms=400,max_restarts=1)
    save(out/'supervisor.json',sup)
    management=dict(read(out/'control.json'),scope=sup['scope'],mode=MODE)
    if retirement:
        management['principal']="private-operator" if personal else config['principal']
    save(out/'control.json',management)
    peer_class=retirement.peer if retirement else NativePeer
    peer=peer_class(product,keys,out,quote_commission=not fee_conflict,full_third=count==3)
    try:
        assert peer.address.startswith('127.0.0.1:')
        svc['venue']=dict(adapter='BINANCE_NATIVE_LOOPBACK',addr=peer.address,ca_der=str(TLS/'ca.der'),
                          credential_ref=account,credential_revision=1)
        if getattr(args, "pool_fixture", False):
            assert product in ("SPOT","PERP") and svc["mode"] == MODE and MODE == "LIVE_CONTROLLED"
            svc.update(capital_fixture_authority_dir=str(profile), recovery={"pg":read(root/'test.json')['pg'],
                "venue_tape":str(out/"peer-trades.jsonl"), "account_witness":str(out/"peer-account.json")})
            if personal:
                if product=="PERP":
                    cli["personal_margin_policy"](svc["domain"])
                del components["worker"]
            else:
                svc.setdefault('execution_risk',{})['account_watch']=True
                svc['allocations'][0]['amount']='2000'
            svc["capital"]["cap"]="8000"
            if getattr(args,'second_spot',False):
                svc['domain']['spot_instruments']=[dict(instrument='ETHUSDT',base='ETH',quote='USDT',strategies=[])]
                if product=='PERP':
                    svc['domain']['margin_policy']='FIXED_USDM_BOOKS_V1'
                    svc['domain']['spot_instruments'][0]['strategies']=['extra']
                else:
                    svc['balances'].update(ETH='0',BTC='0')
                svc['market_sources'].append(dict(svc['market_sources'][0],instrument='ETHUSDT'))
                peer.symbols=('BTCUSDT','ETHUSDT')
                if '--dynamic' in sys.argv:
                    svc['domain']['spot_instruments']=[]
                    svc['market_sources'].pop()
                    svc['balances'].pop('ETH',None)
        if personal:
            assert "worker" not in components and not (out/"worker.json").exists()
            if getattr(args,"resting",False):
                peer.expected_tif="GTC"
                svc['limits']['price_band_bps']=None
                svc['limits']['max_position_notional']='0'
            svc.update(allocations=[dict(strategy='desk-tickets',asset='USDT',amount='2000')],execution_authorizations=[])
            if getattr(args, "full_desk", False):
                assert product == "SPOT" and svc["mode"] == "LIVE_CONTROLLED"
                svc["capital"]["cap"] = svc["allocations"][0]["amount"] = svc["balances"]["USDT"]
            svc['execution_risk']=dict(account_watch=True,refresh_ms=5000,valid_ms=20000)
            bind_manual_operator(svc)
            if not getattr(args, 'supervised_reader', False):
                components.pop('reader')
            save(out/'supervisor.json',sup)
        if getattr(args, "extension_boundary", None) is not None:
            assert personal and args.private_desk_operator and svc["mode"] == "LIVE_CONTROLLED"
            args.extension_boundary.route(svc)
        if receipts:
            assert svc["domain"]["account"] == svc["venue"]["credential_ref"] == "synthetic"
            svc["allow_auto_recovery"] = False
            svc["recovery"]["controlled_spot_receipts"] = True
        save(out/'service.json',svc)
        write_feed(out,product,None,period,lead=8,tail=2400 if getattr(args,"pool_fixture",False) else 220 if retirement else 18 if count==3 else 8)
        if receipts:
            save(out / "reader.json", peer.start_depth(out, reader))
        elif getattr(args, "transfer_depth", None):
            assert args.scenario in {"transfer-revoke", "inventory-exit"} and personal and product == "SPOT"
            args.transfer_depth.depth(out, reader)
        from unittest.mock import patch
        if getattr(args,'second_spot',False):
            wire=out/'eth.jsonl'
            wire.write_text((out/'wire.jsonl').read_text().replace('BTCUSDT','ETHUSDT'))
            save(out/'reader_route1.json',dict(reader,instrument='ETHUSDT',dataset=str(wire),raw_dir=str(out/'reader_route1-raw'),
                ready_file=str(out/'reader_route1-ready.json'),report_path=str(out/'eth-report.json')))
            if '--dynamic' not in sys.argv: components['reader_route1']=dict(program=str(binary('reader')),config=str(out/'reader_route1.json'),log=str(out/'eth.log'))
            save(out/'supervisor.json',sup)
        launch=cli['launch_reviewed']
        processes=[]
        late_readers=[]
        popen=subprocess.Popen
        def record(cmd,*a,**kw):
            child=popen(cmd,*a,**kw)
            if Path(cmd[0])==binary('supervisor'):processes.append(child)
            return child
        try:
            with patch.dict(os.environ,env), patch.dict(launch.__globals__,binary=lambda n:args.bin_dir/(n+EXE)), patch.object(subprocess,'Popen',record):
                initial=dict(expires_at_ns=time.time_ns()+20_000_000_000)
                if personal:
                    with (out/"supervisor.log").open("wb") as log:
                        p=subprocess.Popen([binary("supervisor"),"--config",out/"supervisor.json"],env=env,cwd=out,stdout=log,stderr=log)
                    for i in range(240):
                        assert p.poll() is None
                        if (out/"service-status.json").exists() and read(out/"service-status.json")["responsibilities"]["risk"]["account_watch"]["trusted"]:
                            break
                        time.sleep(.1)
                    else: raise AssertionError("no verified account evidence")
                    if not getattr(args, 'supervised_reader', False) and not getattr(args, 'defer_reader', False):
                        write_feed(out,product,None,250,lead=8,tail=240)
                        late_readers.append(popen([binary("reader"),"--config",out/"reader.json"],env=env))
                    result=dict(status="SERVICE_AUTHORIZED")
                elif retirement:
                    result=launch(out,dict(review_sha256=digest),initial)
                else:
                    def inspect_fixture(lane, service):
                        assert lane == out and service == svc and service["mode"] == "LIVE_CONTROLLED"
                        assert service["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK" and peer.address.startswith("127.0.0.1:")
                        return cli["review_components"](service, dict(funding_source=None, strategy_grants=svc["execution_authorizations"],
                            manual_operator=None, required_components=["journal", "reader", "service", "worker"]))
                    with patch.dict(launch.__globals__, inspect_components=inspect_fixture):
                        result=launch(out,dict(review_sha256=digest),initial)
            p,=processes
            if '--dynamic' in sys.argv:
                assert not read(out/'service.json')['domain']['spot_instruments']
                assert 'reader_route1' not in components
                original=cli['personal_book']
                def submit(*a,**kw):
                    response=original(*a,**kw)
                    if kw.get('submit') and not late_readers:
                        assert kw['submit']['symbol_binding']['base']=='ETH'
                        late_readers.append(popen([binary('reader'),'--config',out/'reader_route1.json'],env=env))
                    return response
                with patch.dict(cli,personal_book=submit):
                    yield out,peer,p,result,count,control,env
            else:
                yield out,peer,p,result,count,control,env
        except Exception:
            for f in ['service-status.install-errors.log','worker.jsonl','service-status.json']:
                if (out/f).exists():print(f,(out/f).read_text()[-430:])
            for name in ['service','worker','reader','supervisor']:
                path=out/(name+'.log')
                if path.exists():print(name,path.read_text(errors='replace')[-360:])
            raise
        finally:
            for child in late_readers:
                if child.poll() is None: child.terminate()
                child.wait(6)
            for p in processes:
                stop_test_supervisor(p)
            time.sleep(.3)
    finally:
        peer.close()


def verify_settlement(root, out, peer, count):
    """Match actual journal fills to the independent HTTPS peer in execution order."""
    params = read(root/'test.json')['pg']
    assert params['host'] == '127.0.0.1' and params['database'] == 'interval_test'
    with pg.connect(**params) as db:
        cur = db.cursor()
        cur.execute("SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY epoch,sequence",
                    ("domain:" + read(out/'service.json')['domain']['domain_id'],))
        facts = [e['payload']['report'] for (e,) in cur.fetchall() if e['type']=='FILL_APPLIED']
    actual = [(f['client_order_id'],int(f['venue_order_id']),int(f['native_trade_id']),Decimal(f['qty']),
               Decimal(f['price']),Decimal(f['fee']),f['fee_asset']) for f in facts]
    expected = [(r['clientOrderId'],r['orderId'],t['id'],Decimal(t['qty']),Decimal(t['price']),
                 Decimal(t['commission']),t['commissionAsset']) for r,trades in peer.orders.values() for t in trades]
    assert actual == expected and len(actual)==count, (actual,expected)
    assert all(t['authenticated'] for t in peer.tape)
    assert all(f[-1]=='USDT' for f in actual)
    fees = sum(f[-2] for f in actual)
    # These fixtures close in full. With no funding and quote-only fees the
    # final cash equation is the same for Spot and the linear perpetual.
    cash = Decimal('5000') - fees + sum(
        Decimal(t['qty'])*Decimal(t['price'])*(1 if order['side']=='SELL' else -1)
        for order,trades in peer.orders.values() for t in trades)
    verify_flat_account(out,cash)
    return fees,cash

def run(args,root,product,language,fee_conflict=False,changed_source=False,*,broken_step=False):
    tag=product+'-'+language
    with supervised(args,root,product,language,fee_conflict,changed_source,broken_step=broken_step) as lane:
        out,peer,p,result,count,_,env=lane
        if changed_source or broken_step:
            assert result['status'] in ('SERVICE_AUTHORIZED','SUPERVISOR_BLOCKED_CHECK_LANE'),result
            for _ in range(120):
                report=read(out/'supervisor-report.json')
                if report['state']=='BLOCKED' and report['components']['worker'].get('process_state')=='EXITED':break
                time.sleep(.05)
            assert report['state']=='BLOCKED' and not peer.submitted,report['state']
            assert report['components']['worker'].get('process_state')=='EXITED'
            log = (out/'worker.log').read_text().lower()
            assert any(label in log for label in ('python strategy callback', 'external strategy callback')), log[-320:]
            if changed_source:
                row=report["components"]["worker"]
                assert row["status"]=="FAILED" and "restart_state" not in row, row
            if broken_step:
                first=report["components"]["worker"]["pid"]
                for _ in range(240):
                    row=read(out/"supervisor-report.json")["components"]["worker"]
                    if row.get("restart_state")=="EXHAUSTED":break
                    time.sleep(.05)
                assert row["pid"]!=first and row["restart_attempts"]==1 and row["restart_state"]=="EXHAUSTED",row
                assert not peer.submitted
                print(tag,"bounded restart failed closed after one retry")
            print(tag,'blocked without submission')
            return
        assert result['status']=='SERVICE_AUTHORIZED' and result['pid']==p.pid,result
        for _ in range(240):
            if p.poll() is not None:break
            if read(out/'supervisor-report.json')['state']=='BLOCKED':break
            if (out/'service-status.json').exists():
                try:
                    status=read(out/'service-status.json')
                except (PermissionError,FileNotFoundError):
                    # Windows can deny an open while the previous generation is retired.
                    time.sleep(.05)
                    continue
                r=status['responsibilities']
                if fee_conflict and status['backpressure'] and (out/'raw/reader-report.json').exists():break
                if status['fills']==count and r['journal_durable']==r['economic_sequence'] and not status['open_orders']:break
            time.sleep(.05)
        print(tag,len(peer.orders),'venue orders',flush=True)
        assert len(peer.submitted)==len(peer.orders)==count
        assert [v[0]['side'] for v in peer.orders.values()]==['BUY']+['SELL']*(count-1)
        if fee_conflict:
            assert status['fills']==1 and status['open_orders']==1 and status['unresolved_settlement']
            assert status['backpressure'] and r['position_count']==1
            assert 'GATEWAY_INTEGRITY_FAULT' in (out/'worker.jsonl').read_text()
            print(tag,'fee conflict held as unresolved',flush=True)
            return
        assert status['fills']==status['gateway_sent']==count and not status['open_orders']
        assert [Decimal(v[0]['executedQty']) for v in peer.orders.values()]==[count-1]+[1]*(count-1)
        assert r['journal_durable']==r['economic_sequence'] and not r['reserved'] and not r['position_count']
        assert not status['unresolved_settlement'] and not status['backpressure']
        fees,cash=verify_settlement(root,out,peer,count)
        history=json.loads(subprocess.check_output([args.bin_dir/("myrmeon-control"+EXE),
            "history-live",out,"orders","0","25"],env={**os.environ,**env},timeout=30))
        assert len(history["data"])==count
        for order in history["data"]:
            stages=[e["stage"] for e in order["timeline"]]
            assert stages[0]=="ORDER_INSTALLED" and "FILL_APPLIED" in stages and "ORDER_TERMINAL" in stages,stages
            assert order["state"]=="FILLED" and order["failure"] is None
            assert "provenance" not in json.dumps(order["timeline"])
        print(tag,'reconciled after second response lost','positions',r['position_count'],'fees',fees,'USDT','cash',cash,flush=True)

if __name__=='__main__':
    if not __debug__:
        raise SystemExit('Run without -O. This fixture requires assertions.')
    parser=argparse.ArgumentParser()
    parser.add_argument('--bin-dir',type=Path,required=True)
    parser.add_argument('--pg-bin',type=Path,required=True)
    parser.add_argument('--failure-only',action='store_true')
    parser.add_argument('--retry-test',action='store_true')
    parser.add_argument('--rust-process',type=Path)
    args=parser.parse_args()
    args.bin_dir=args.bin_dir.resolve()
    with tempfile.TemporaryDirectory(prefix='svc-') as tmp:
        root=Path(tmp)
        with database(root,args.pg_bin):
            run(args,root,'SPOT','PYTHON',changed_source=True)
            if args.rust_process:run(args,root,'SPOT','RUST_PROCESS',changed_source=True)
            if args.retry_test:
                run(args,root,'SPOT','PYTHON',broken_step=True)
                if args.rust_process:run(args,root,'SPOT','RUST_PROCESS',broken_step=True)
            if args.failure_only or args.retry_test:sys.exit(0)
            for algorithm in SCHEDULES:
                run(args,root,'SPOT',algorithm)
            run(args,root,'SPOT','graph',fee_conflict=True)
            for product in ('SPOT','PERP'):
                for language in ('graph','RUST','PYTHON'):
                    run(args,root,product,language)
                if args.rust_process:run(args,root,product,'RUST_PROCESS')
