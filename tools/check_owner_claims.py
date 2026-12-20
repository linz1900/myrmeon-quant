"""Controlled-only multi-outcome owner. No real market, account or network inputs."""
import argparse,sys,tempfile,json,time,os,subprocess,uuid
from pathlib import Path
from hashlib import sha256
from unittest.mock import patch
from datetime import datetime,timezone,timedelta
from check_supervised_execution import EXE,MODE,cli,database,setup,read,save,TLS,stop_test_supervisor
from check_supervised_retirement import wait_for
from eth_account import Account

def _option(name):
    """Read one test-only command-line value; sys.argv already carries fixture flags."""
    for index, value in enumerate(sys.argv):
        if value == name and index + 1 < len(sys.argv):
            return sys.argv[index + 1]
        if value.startswith(name + '='):
            return value.split('=', 1)[1]
    return None

def exercise(root,bins,reviewed_worker=None):
    out,uid,_=setup(argparse.Namespace(out=root/'test',pg_config=root/'test.json'))
    profile=out/'profile'
    profile.mkdir()
    binary=lambda name:bins/('myrmeon-'+name+EXE)
    env=dict(os.environ,LOCALAPPDATA=str(profile),XDG_DATA_HOME=str(profile),MYRMEON_OPERATOR_ROOT=str(profile))
    account='fixture-'+uuid.uuid4().hex
    keys={k:str(uuid.uuid4()) if k=='api_key' else 'fixture-'+uuid.uuid4().hex for k in ['api_key','api_secret','passphrase','wallet_seed']}
    signer=Account.from_key(sha256(keys['wallet_seed'].encode()).digest()).address
    product='PREDICTION_CLAIM'
    def control(*cmd,data=None):
        return json.loads(subprocess.check_output([binary('control'),*cmd],input=json.dumps(data).encode(),env=env,timeout=10))
    assert control('credentials','status')['accounts']==[]
    control('credentials','apply',data=dict(action='put',command_id=uuid.uuid4().hex,account_id=account,expected_revision=0,
        venue='polymarket',product=product,environment=MODE,account_scope=signer,signature_type='EOA',credentials=keys))
    small='--small-first' in sys.argv
    slow='--slow-allowance' in sys.argv
    outage='--db-outage-check' in sys.argv
    handoff='--handoff-check' in sys.argv
    end_crash='--archive-crash-check' in sys.argv or '--archive-renamed-crash-check' in sys.argv
    fill_gtc='--fill-gtc' in sys.argv
    partial_gtc='--partial-gtc' in sys.argv
    cancel_fill='--cancel-fill-gtc' in sys.argv
    fill_peer={}
    if fill_gtc or partial_gtc or cancel_fill:
        fill_peer['fill_gtc']=True
        if partial_gtc: fill_peer['partial_gtc']=4
        if cancel_fill: fill_peer.update(partial_gtc=0,cancel_fill=True)
    if slow:
        assert small
        env.update(MYRMEON_LOOPBACK_VERIFY_ALLOWANCE='1',MYRMEON_LOOPBACK_DEMAND_TLS='1')
    personal='--personal' in sys.argv
    reader_resume='--reader-resume-check' in sys.argv
    if reader_resume:
        assert personal and not (small or slow or outage or handoff or end_crash)
    no_whole_account='--no-whole-account' in sys.argv
    expect_blocker=_option('--expect-blocker')
    if expect_blocker is not None:
        assert no_whole_account,"--expect-blocker requires the no-whole-account fixture"
    if no_whole_account:
        assert personal,"--no-whole-account is defined only for the isolated personal fixture"
    empty=personal or '--empty-owner' in sys.argv
    resting=personal or '--resting' in sys.argv
    dynamic='--dynamic' in sys.argv
    terminal=empty or '--terminal' in sys.argv or resting or dynamic
    readers=[]
    if dynamic:
        assert '--mixed' in sys.argv and not resting and '--limited' not in sys.argv
    markets=[dict(id=str(n),conditionId='0x'+format(n,'064x'),version='v2',negRisk=False,outcomes='["Yes","No"]',
        positionIds=[str(n),str(n+1)]) for n in (512,768)]
    assets={'512':markets[0]['conditionId'],'513':markets[0]['conditionId'],'768':markets[1]['conditionId']}
    save(out/'peer.json',dict(version='v2',negative_risk=False,asset_id='512',fixture_claims=assets,small_first=small,slow_allowance=slow,hold_watch='--delay-watch' in sys.argv,slow_success='--slow-success' in sys.argv,mixed_terms='--mixed' in sys.argv,condition=assets['512'],
        managed_credentials=True,case='full' if resting or dynamic else 'roundtrip' if terminal else 'full',**({'tif':'GTC'} if resting else {}),**fill_peer))
    (out/'allow-finality').touch()
    peer=subprocess.Popen([sys.executable,Path(__file__).with_name('polymarket_native_peer.py'),out],stdin=subprocess.PIPE,env=env)
    peer.stdin.write(json.dumps(keys).encode())
    peer.stdin.close()
    processes=[]
    try:
        wait_for(lambda:(out/'peer-ready.json').exists(),bool,seconds=6)
        endpoints=read(out/'peer-ready.json')
        assert all(v.startswith('127.0.0.1:') for v in endpoints.values())
        venue=dict(adapter='POLYMARKET_NATIVE_LOOPBACK',addr=endpoints['clob'],polygon_rpc_addr=endpoints['polygon'],
            credential_ref=account,credential_revision=1,ca_der=str(TLS/'ca.der'),timeout_ms=5000,reconciliation_poll_ms=100,claims=[])
        svc=read(out/'service.json')
        svc.pop('strategy_management')
        recovery=dict(pg=read(root/'test.json')['pg'],venue_tape=str(out/'peer-tape'),account_witness=str(out/'peer-state'))
        if no_whole_account:
            # Test-only injection: withhold every whole-account history input.
            # The durable per-order evidence and the current account_watch
            # observation stay untouched. --expect-blocker only records the
            # expected old-code rejection and never advances to recovery.
            recovery=dict(pg=recovery['pg'])
        svc.update(mode=MODE,quote='pUSD',fee_bps=1000,market_sources=[],venue=venue,balances={'pUSD':'20'},
                   capital_fixture_authority_dir=str(profile),allocations=[dict(strategy='original',amount='6',asset='pUSD')],
                   recovery=recovery)
        limited='--limited' in sys.argv
        svc['capital']['cap']='12' if limited else '18'
        svc['limits']['price_band_bps']=10000
        repair="--repair" in sys.argv
        if repair:
            assert terminal
            svc['limits'].update(min_order_notional="16",max_order_notional="15",max_in_flight_notional="15")
        components={k:dict(program=str(binary(n)),config=str(out/(k+'.json')),log=str(out/(k+'.log')))
            for k,n in dict(journal='journal',service='trading-service',worker='strategy-worker').items()}
        if reviewed_worker:
            svc['allocations'][0]['strategy']=reviewed_worker['strategy_id']
        if terminal:
            svc['allocations'][0]['strategy']='single-order'
            del components['worker']
        routes=[]
        grants=[]
        for index,(asset,condition) in enumerate(assets.items()):
            if empty and index: break
            market=next(m for m in markets if m['conditionId']==condition)
            mapped=json.loads(subprocess.check_output([binary('reader'),'--polymarket-claims'],input=json.dumps([market]).encode()))[0]
            claim=next(c for c in mapped['outcomes'] if c['asset_id']==asset)
            instrument=claim['instrument']
            scope=dict(venue='polymarket',product=product,instrument=instrument)
            strategy='book'+str(index) if index else svc['allocations'][0]['strategy']
            binding=next(b for b in claim['source_bindings'] if b['channel']=='BOOK_DELTA')
            if not empty:
                spec=cli['compose'](strategy,scope,binding,[dict(id='enter',when=dict(kind='ALWAYS'),action=dict(kind='PLACE_NATIVE',side='BUY',native_order=dict(order_type='FAK'),
                    total_pusd=dict(kind='CONST',value='4.4' if index==2 and '--mixed' in sys.argv else '5.5'),price=dict(kind='CONST',value='0.5')))])
                compiled=json.loads(subprocess.check_output([binary('replay'),'--research'],input=json.dumps(dict(spec,action='compose')).encode()))
                assert compiled['ok'],compiled.get('validation')
                req=compiled['request']
                if reviewed_worker and not index:
                    assert scope=={k:reviewed_worker[k] for k in scope}
                    req=dict(program=reviewed_worker['program'],manifest=reviewed_worker['manifest'],execution_scope=scope)
                    binding,=req['manifest']['source_bindings']
                    assert req['program']['rules'][0]['action']['side']=='BUY'
                routes.append(req)
            svc['balances'][instrument]='0'
            svc['market_sources'].append(dict(scope,authorized_scope=binding['authorized_scope']))
            venue['claims'].append(dict(market=market,asset_id=asset,tick_size='0.01',fee_upper_bps=500 if index==2 else 1000))
            if not index:
                svc['base']=instrument
                svc['domain'].update(scope,account=account,spot_instruments=[])
                if not empty:
                    digest=next(x['sha256'] for x in compiled['validation']['digests']['values'] if x['name']=='manifest')
                    if reviewed_worker:
                        digest=reviewed_worker['reviewed_manifest_digest']
                    grant=dict(schema='myrmeon-strategy-execution-authorization/1',strategy_id=strategy,strategy_version='v1',
                               authorization_ref='fixture-grant',manifest_digest=digest,max_order_deadline_ns=5000000000,auth_generation=1,
                               single_execution=dict(id='first',principal='private-operator'),
                               program_digest=sha256(json.dumps(req['program'],sort_keys=True,separators=(',',':')).encode()).hexdigest())
                    svc['execution_authorizations']=[grant]
                    cli['manual_settings'](dict(service=svc,live_grant=grant),req,None)
                    svc['execution_risk'].update(refresh_ms=5000,valid_ms=20000)
                    worker=dict(scope,strategy_id=strategy,service_addr=svc['bind'],boot_file=svc['boot_file'],token=svc['token'],
                        logical_run=uid,mode=MODE,manifest=req['manifest'],program=req['program'],engine='component-plan',
                        decision_triggers=['BOOK_DELTA'],source_bindings=[binding],component_plan=req['manifest']['calculation_plan'],
                        state_path=str(out/'state.json'),log_path=str(out/'worker.jsonl'),ready_file=str(out/'worker-ready.json'))
                    save(out/'worker.json',worker)
            else:
                svc['domain']['spot_instruments'].append(dict(instrument=instrument,base=instrument,quote='pUSD',strategies=[]))
            name='reader_route'+str(index) if index else 'reader'
            feed=out/(name+'.jsonl')
            def write_feed(asset=asset, condition=condition, feed=feed):
                start=time.time_ns()
                with feed.open('w') as f:
                    for i in range(600):
                        at=start+i*200000000
                        doc=dict(market=condition,timestamp=str(at//1000000))
                        if not i:
                            doc.update(event_type='book',asset_id=asset,bids=[dict(price='0.25',size='100')],asks=[dict(price='0.50',size='100')])
                        else:
                            doc.update(event_type='price_change',price_changes=[dict(asset_id=asset,side='BUY',price='0.25',size=str(100+i))])
                        if terminal and not resting:
                            # The second order sees the repriced bid, not the pre-entry book.
                            if i==8:
                                doc["price_changes"].extend([dict(asset_id=asset,side="SELL",price="0.70",size="100"),
                                                             dict(asset_id=asset,side="SELL",price="0.50",size="0")])
                            if i>=9:
                                doc["price_changes"][0]["price"]="0.60"
                        print(json.dumps(dict(text=json.dumps(doc),received_at_ns=at,available_at_ns=at)),file=f)
            write_feed()
            reader=dict(read(out/'reader.json'),**scope,polymarket_market=market,authorized_scope=binding['authorized_scope'],
                dataset=str(feed),wire_protocol='polymarket',publish_depth=1,interval_ms=200,raw_dir=str(out/(name+'-raw')),
                report_path=str(out/(name+'-report.json')),ready_file=str(out/(name+'-ready.json')))
            if slow:
                reader["market_policy"]=dict(cut_deadline_ns=150000000)
                reader.pop("cut_deadline_ns",None)
            save(out/(name+'.json'),reader)
            components[name]=dict(config=str(out/(name+'.json')),program=str(binary('reader')),log=str(out/(name+'.log')))
        if empty:
            assert not binary("strategy-worker").exists() and not binary("replay").exists()
            svc.update(allocations=[],execution_authorizations=[],
                       execution_risk=dict(account_watch=True,refresh_ms=5000,valid_ms=20000))
            if not personal:
                # Historical dedicated-pool fixture only.
                svc["capital_management"] = True
            if personal:
                if not reader_resume:
                    del components["reader"]
                svc.update(allocations=[dict(strategy="desk-tickets",amount="18",asset="pUSD")])
                svc["execution_risk"]["manual_operator"]="personal-order-v1"
                svc["limits"].update(max_order_notional="18",max_in_flight_notional="18")
                if small:
                    svc['limits'].update(min_order_notional="0",max_order_notional="0.11",max_in_flight_notional="0.11")
                    svc['capital']['cap']=svc['allocations'][0]['amount']="0.11"
                    cli['personal_wallet'](svc)
                    assert svc['allocations'][0]['amount']=="20"
        elif dynamic:
            # Keep only the first outcome in the actual boot configuration.
            # Supply each subsequent book only once its registration is durable.
            svc['allocations']=[]
            svc['limits'].update(max_order_notional='18',max_in_flight_notional='18')
            svc['balances']={'pUSD':'20',svc['base']:'0'}
            svc['domain']['spot_instruments']=[]
            svc['market_sources']=svc['market_sources'][:1]
            venue['claims']=venue['claims'][:1]
            for index in (1,2):
                del components['reader_route'+str(index)]
            routes=[]
            intents=[]
            for num,asset in enumerate(assets):
                market=next(m for m in markets if m['conditionId']==assets[asset])
                order=dict(side='BUY',order_type='FAK',price='0.5',total_pusd='4.2' if num==2 else '5.5')
                intent=dict(kind='SINGLE_EXECUTION',order=order,market=market,asset_id=asset,
                    outcome='No' if num==1 else 'Yes',tick_size='0.01',fee_upper_bps=500 if num==2 else 1000,
                    capital='18',max_order=order['total_pusd'],execution_id='example-'+str(num))
                with patch.dict(cli['native'].__globals__,binary=lambda n:bins/(n+EXE),PROGRAM=Path(__file__).resolve().parents[1]/'release',document=lambda p:read(p.parent.parent/'templates'/p.name)):
                    _,request=cli['connection_plan'](intent,dict(account_id=account,revision=1),time.time_ns()+30000000000,reuse=True)
                routes.append(request)
                intents.append(intent)
        elif terminal:
            svc['allocations']=[]
            routes=[]
            for num,side in enumerate(("BUY",) if resting else ("BUY","SELL")):
                order=dict(side=side,order_type="FAK",price="0.5" if not num else "0.6")
                if resting:order.update(order_type="GTC",quantity="10")
                elif num:order["quantity"]="20"
                else:order["total_pusd"]="5.5"
                intent=dict(kind="SINGLE_EXECUTION",order=order,market=markets[0],asset_id="512",outcome="Yes",tick_size="0.01",
                            fee_upper_bps=1000,capital="18",max_order="15",execution_id="example-"+str(num))
                with patch.dict(cli["native"].__globals__,binary=lambda n:bins/(n+EXE),PROGRAM=Path(__file__).resolve().parents[1]/"release",document=lambda p:read(p.parent.parent/"templates"/p.name)):
                    _,request=cli["connection_plan"](intent,dict(account_id=account,revision=1),time.time_ns()+30000000000,reuse=svc["base"])
                routes.append(request)
        save(out/'service.json',svc)
        if no_whole_account:
            configured=read(out/'service.json')['recovery']
            assert set(configured)=={'pg'},("no-whole-account recovery config must be pg only",configured)
            assert not (out/'peer-state').exists() and not (out/'peer-tape').exists(),"whole-account inputs must be absent before the run"
        domain='polymarket-'+svc['base']
        save(out/'control.json',dict(read(out/'control.json'),scope=domain,mode=MODE,principal='private-operator'))
        save(out/'supervisor.json',dict(product_lane=True,components=components,scenario=[],work_dir=str(out),boot_file=svc['boot_file'],
            report_path=str(out/'supervisor-report.json'),control_addr=svc['bind'],token=svc['token'],control_token=svc['control_token'],
            mode=MODE,scope=domain,shutdown=False))
        orig=subprocess.Popen
        def record(cmd,*a,**kw):
            p=orig(cmd,*a,**kw)
            if Path(cmd[0])==binary('supervisor'):processes.append(p)
            return p
        def posts():
            return [j['post'] for j in map(json.loads,(out/'peer.jsonl').read_text().splitlines()) if 'post' in j]
        with patch.dict(os.environ,env),patch.dict(cli['native'].__globals__,binary=lambda n:bins/(n+EXE)),patch.object(subprocess,'Popen',record):
            if empty:
                assert "worker" not in components and not svc["execution_authorizations"]
                with (out/"supervisor.log").open("wb") as log:
                    started=time.monotonic_ns()
                    proc=subprocess.Popen([binary("supervisor"),"--config",out/"supervisor.json"],env=env,cwd=out,stdout=log,stderr=log)
                def observed():
                    assert proc.poll() is None
                    if (out/"service-status.json").exists():
                        return read(out/"service-status.json")["responsibilities"]["risk"]["account_watch"]
                if personal:
                    wait_for(observed,bool)
                    if reader_resume:
                        from check_personal_resume import cold_recovery
                        (out/"watch-release").touch()
                        wait_for(observed,lambda w:w and w["trusted"],seconds=20)
                        cold_recovery(out, bins, proc, control, write_feed, posts, delayed=False)
                        return
                    def op(kind,key,**kw):
                        save(out/'query.json',dict(operation=kind,request_id=key,**kw))
                        return control('--config',str(out/'control.json'),'--action','personal-order','--command-id',uuid.uuid4().hex,'--request',str(out/'query.json'))
                    def until(key,*states):
                        r=wait_for(lambda:op('STATUS',key),lambda v:v['state'] in states,seconds=12)
                        print(key,r,flush=True)
                        return r
                    def review(key,qty='10',duration=30):
                        terms=dict(schema='myrmeon-order-request/1',request_id=key,account_scope=account,book='personal',origin='PERSONAL',
                            policy_version=1,authorization_generation=1,deadline_ns=str(time.time_ns()+int(duration*10**9)),wait_policy='UNTIL_DEADLINE',
                            order=dict(venue='polymarket',product=product,instrument=instrument,side='BUY',order_type='GTC',
                            quantity_kind='SHARES',quantity=qty,price='0.01' if small and key=='normal' else '0.5',fee_upper_bps=1000,max_order='0.11' if small and key=='normal' else '18',market_spec=venue['claims'][0]))
                        return dict(terms=terms,review_sha256=op('PREVIEW',key,terms=terms)['review_sha256'])
                    op('SUBMIT','withdraw',**review('withdraw'))
                    assert not until('withdraw','WAITING')['funds_reserved']
                    op('WITHDRAW','withdraw')
                    until('withdraw','WITHDRAWN')
                    op('SUBMIT','expiry',**review('expiry',duration=1))
                    until('expiry','EXPIRED')
                    if fill_gtc or partial_gtc or cancel_fill:
                        pin=review("normal")
                        op("SUBMIT","normal",**pin)
                        (out/"watch-release").touch()
                        wait_for(observed,lambda w:w and w["trusted"],seconds=20)
                        write_feed()
                        readers.append(subprocess.Popen([binary("reader"),"--config",out/"reader.json"],env=env))
                        if fill_gtc:
                            final_state=until("normal","FILLED")
                            expected_filled="10"; terminal_state="FILLED"
                            assert len(posts())==1,posts()
                        elif partial_gtc:
                            current=until("normal","PARTIALLY_FILLED")
                            row=current["orders"][0]
                            assert row["filled"]=="4",row
                            op("CANCEL","normal",order=row["id"],order_revision=row["revision"])
                            final_state=wait_for(lambda:op("STATUS","normal"),lambda x:x.get("state") in ("CANCELED","CANCELLED","FILLED"),seconds=20)
                            assert final_state["orders"][0]["filled"]=="4",final_state
                            assert final_state["state"] in ("CANCELED", "CANCELLED"), final_state
                            expected_filled="4"; terminal_state=final_state["state"]
                            assert len(posts())==1,posts()
                        else:
                            current=until("normal","ACKED")
                            row=current["orders"][0]
                            op("CANCEL","normal",order=row["id"],order_revision=row["revision"])
                            final_state=wait_for(lambda:op("STATUS","normal"),lambda x:x.get("state") in ("FILLED","CANCELED","CANCELLED"),seconds=20)
                            assert final_state["orders"][0]["filled"]=="10",final_state
                            assert final_state["state"] == "FILLED", final_state
                            expected_filled="10"; terminal_state="FILLED"
                            assert len(posts())==1,posts()
                        first_id=final_state["order_id"]; seq0=final_state["journal_sequence"]
                        op("SUBMIT","normal",**pin)
                        time.sleep(.3)
                        op("SUBMIT","normal",**pin)
                        assert len(posts())==1
                        stop_test_supervisor(proc)
                        with (out/"supervisor.log").open("ab") as log:
                            proc=subprocess.Popen([binary("supervisor"),"--config",out/"supervisor.json"],env=env,cwd=out,stdout=log,stderr=log)
                        def native_restored():
                            path=out/"service-ready.json"
                            return read(path) if path.exists() else {}
                        if expect_blocker is not None:
                            ready=wait_for(native_restored,lambda r:r.get("restore_epoch")==2,seconds=45)
                            recovery_status=read(out/"service-status.recovery.json")
                            differences=recovery_status.get("witness_differences") or []
                            assert any(str(row).startswith(expect_blocker) for row in differences),recovery_status
                            assert recovery_status.get("account_witness_configured") is False,recovery_status
                            assert recovery_status.get("account_witness_digest") is None,recovery_status
                            assert ready.get("economic_restore_complete") is False,ready
                            assert ready.get("reconciled_in_memory") is False,ready
                            assert ready.get("stopped") is True,ready
                            assert ready.get("restore_reason")=="VENUE_RECONCILIATION_INCOMPLETE",ready
                            assert len(posts())==1,posts()
                            assert not (out/'peer-state').exists() and not (out/'peer-tape').exists(),"whole-account inputs appeared during the run"
                            print("EXPECTED_BLOCKER_CONFIRMED",json.dumps(dict(
                                blocker=expect_blocker,restore_reason=ready.get("restore_reason"),
                                witnesses=differences,posts=len(posts()),
                                account_witness_configured=recovery_status.get("account_witness_configured"),
                                account_witness_digest=recovery_status.get("account_witness_digest"),
                                peer_state_present=(out/'peer-state').exists(),
                                peer_tape_present=(out/'peer-tape').exists()),sort_keys=True),flush=True)
                            return
                        ready=wait_for(native_restored,lambda r:r.get("restore_epoch")==2 and r.get("reconciled_in_memory") and r.get("economic_restore_complete"),seconds=45)
                        if no_whole_account:
                            recovery_status=read(out/"service-status.recovery.json")
                            liability=recovery_status.get("liability_recovery") or {}
                            assert recovery_status.get("account_witness_configured") is False,recovery_status
                            assert recovery_status.get("account_witness_digest") is None,recovery_status
                            assert recovery_status.get("recovery_basis")=="PERSONAL_LIABILITY_ONLY",recovery_status
                            assert recovery_status.get("liability_recovered") is True,recovery_status
                            assert liability.get("complete") is True and liability.get("strict_restore_complete") is False,liability
                            assert any(str(row).startswith("EXTERNAL_ACCOUNT_WITNESS_REQUIRED") for row in recovery_status.get("witness_differences") or []),recovery_status
                            assert not (out/'peer-state').exists() and not (out/'peer-tape').exists(),"whole-account inputs appeared during the run"
                            print("NO_WHOLE_ACCOUNT_RECOVERY",json.dumps(dict(
                                restore_reason=ready.get("restore_reason"),
                                witnesses=recovery_status.get("witness_differences"),
                                liability_recovery=liability,basis=recovery_status.get("recovery_basis")),sort_keys=True),flush=True)
                        recovered=until("normal",terminal_state)
                        assert recovered["order_id"]==first_id and recovered["journal_sequence"]>=seq0
                        assert recovered["orders"][0]["filled"]==expected_filled,recovered
                        assert len(posts())==1
                        print("PASS native read-only recovered",terminal_state,"order filled",expected_filled,flush=True)
                        resumed=wait_for(lambda:op("RESUME_ACCOUNT","resume-native",epoch=2,risk_domain=svc["domain"]["risk_domain"]),lambda r:r.get("state")!="WAITING_FOR_ACCOUNT_AND_JOURNAL",seconds=20)
                        assert resumed["state"]=="READY",resumed
                        if not fill_gtc:
                            print("PASS explicit resume after recovered partial/cancel-fill order",flush=True)
                            return
                        readers[-1].terminate()
                        readers[-1].wait(5)
                        write_feed()
                        readers.append(subprocess.Popen([binary("reader"),"--config",out/"reader.json"],env=env))
                        wait_for(observed,lambda w:w and w["trusted"],seconds=20)
                        after=review("after-recovery")
                        op("SUBMIT","after-recovery",**after)
                        done=until("after-recovery","FILLED")
                        assert len(posts())==2 and done["order_id"]!=first_id
                        print("PASS new filled order after native recovery",flush=True)
                        return
                    maintenance="--maintenance" in sys.argv or "--emergency" in sys.argv
                    if maintenance:
                        (out/"watch-release").touch()
                        wait_for(observed,lambda w:w and w["trusted"],seconds=20)
                        if slow:
                            write_feed()
                            feed=subprocess.Popen([binary("reader"),"--config",out/"reader.json"],env=env)
                            readers.append(feed)
                            time.sleep(1)
                            op("SUBMIT","unwritten",**review("unwritten",duration=.24))
                            assert until("unwritten","PROVEN_NOT_SENT","REJECTED","EXPIRED")["state"]=="PROVEN_NOT_SENT"
                            assert not posts()
                            feed.terminate()
                            feed.wait(5)
                        ack=control('--config',str(out/'control.json'),'--action','stop','--command-id',uuid.uuid4().hex,
                            '--reason','user-emergency' if '--emergency' in sys.argv else 'maintenance-upgrade-test')
                        assert ack["durable_ack"]
                        stop_test_supervisor(proc)
                        if outage:
                            # Stop only this fixture database. Recovery must report it
                            # precisely, launch no writer, and succeed against the same
                            # original cluster after the user restores it.
                            if not (out/"launch.json").exists():
                                save(out/"launch.json",dict(review="fixture-db-outage",at_ns=time.time_ns()))
                            pg_params=read(root/"test.json")["pg"]
                            ctl=Path(sys.argv[2])/("pg_ctl"+EXE)
                            opts=dict(stdout=subprocess.DEVNULL,stderr=subprocess.STDOUT,creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
                            cfg=read(out/"supervisor.json")
                            if "reader" not in cfg["components"]:
                                cfg["components"]["reader"]=dict(config=str(out/"reader.json"),program=str(binary("reader")),log=str(out/"reader.log"))
                                save(out/"supervisor.json",cfg)
                            before=len(processes)
                            stopped=False
                            try:
                                subprocess.run([ctl,"-D",str(root/"cluster"),"-m","fast","-w","stop"],check=True,**opts)
                                stopped=True
                                try:
                                    with patch.dict(os.environ,env),patch.dict(cli["native"].__globals__,binary=lambda n:bins/(n+EXE)):
                                        cli["resume_owner"](out)
                                except cli["RecoveryFault"] as fault:
                                    assert fault.code=="RECOVERY_DB_UNREACHABLE",fault.code
                                    assert fault.context["component"]=="journal" and fault.context["phase"]=="database"
                                    assert fault.context["retryable"] is True and fault.context["submitted"] is False
                                    assert fault.context["automatic_start"] is False
                                    assert str(pg_params["port"]) in fault.detail and pg_params["password"] not in fault.detail
                                else:
                                    raise AssertionError("recovery must report the stopped Journal database")
                                assert len(processes)==before,"offline recovery launched another supervisor"
                                print("PASS database outage RECOVERY_DB_UNREACHABLE, zero writer launched; same cluster now restarted",flush=True)
                            finally:
                                if stopped:
                                    subprocess.run([ctl,"-D",str(root/"cluster"),"-o",f"-h 127.0.0.1 -p {pg_params['port']}","-w","start"],check=True,**opts)
                            with patch.dict(os.environ,env),patch.dict(cli["native"].__globals__,binary=lambda n:bins/(n+EXE)):
                                cli["resume_owner"](out)
                            proc=processes[-1]
                        else:
                            with (out/"supervisor.log").open("ab") as log:
                                proc=subprocess.Popen([binary("supervisor"),"--config",out/"supervisor.json"],env=env,cwd=out,stdout=log,stderr=log)
                        wait_for(lambda:read(out/"service-ready.json") if (out/"service-ready.json").exists() else {},
                            lambda r:r.get("restore_epoch")==2,seconds=30)
                        restore_epoch=2
                        if handoff:
                            handed=read(out/"supervisor-report.json")
                            request=dict(launch_id=handed["launch_id"],command_id=uuid.uuid4().hex)
                            temporary=out/(".shutdown-"+request["command_id"])
                            save(temporary,request)
                            os.replace(temporary,out/"supervisor-shutdown.json")
                            exited=wait_for(lambda:read(out/"supervisor-report.json"),lambda r:r.get("state")=="EXITED",seconds=30)
                            assert exited.get("shutdown_reason")=="MAINTENANCE_HANDOFF_DURABLE_AND_WRITERS_STOPPED",exited.get("shutdown_reason")
                            proc.wait(5)
                            assert not posts()
                            print("PASS maintenance handoff: durable stopped writer exited with blocked recovery",flush=True)
                            with (out/"supervisor.log").open("ab") as log:
                                proc=subprocess.Popen([binary("supervisor"),"--config",str(out/"supervisor.json")],env=env,cwd=out,stdout=log,stderr=log)
                            wait_for(lambda:read(out/"service-ready.json") if (out/"service-ready.json").exists() else {},lambda r:r.get("restore_epoch")==3,seconds=30)
                            restore_epoch=3
                        if end_crash:
                            before=control("--config",str(out/"control.json"),"--action","status")["journal"]["durable_prefix"]
                            first=op("RESUME_ACCOUNT","restore",epoch=restore_epoch,risk_domain=svc["domain"]["risk_domain"])
                            assert first["state"]=="WAITING_FOR_ACCOUNT_AND_JOURNAL",first
                            wait_for(lambda:control("--config",str(out/"control.json"),"--action","status"),lambda s:s["journal"]["durable_prefix"]>=before+1,seconds=15)
                            stop_path=Path(read(out/"service.json")["stop_file"])
                            archive=stop_path.with_suffix(f".maintenance-{before+1}.json")
                            assert stop_path.exists() and not archive.exists(),"expected crash between durable maintenance end and archive"
                            stop_test_supervisor(proc)
                            if "--archive-renamed-crash-check" in sys.argv:
                                stop_path.rename(archive)  # File state of a crash immediately after the atomic archive rename.
                            with (out/"supervisor.log").open("ab") as log:
                                proc=subprocess.Popen([binary("supervisor"),"--config",str(out/"supervisor.json")],env=env,cwd=out,stdout=log,stderr=log)
                            wait_for(lambda:read(out/"service-ready.json") if (out/"service-ready.json").exists() else {},lambda r:r.get("restore_epoch")==restore_epoch+1,seconds=30)
                            restore_epoch+=1
                            print("PASS maintenance-end durable crash window restarted; unchanged stop file preserved until explicit resume",flush=True)
                        def resume():
                            r=op("RESUME_ACCOUNT","restore",epoch=restore_epoch,risk_domain=svc["domain"]["risk_domain"])
                            print("resume",r,flush=True)
                            return r
                        if slow:
                            with patch.dict(os.environ,env),patch.dict(cli["native"].__globals__,binary=lambda n:bins/(n+EXE)):
                                cli["resume_personal_account"](out)
                            result={"state":control("--config",str(out/"control.json"),"--action","status")["send_control"]}
                            assert result["state"]=="AUTHORIZED"

                        else:
                            result=wait_for(resume,lambda r:r.get("state")!="WAITING_FOR_ACCOUNT_AND_JOURNAL",seconds=20)
                        assert not posts()
                        if "--emergency" in sys.argv:
                            assert result["state"]=="STOP_REMAINS_ACTIVE"
                            print("PASS emergency stop retained")
                            return
                        if not slow: assert result["state"]=="READY",result
                    pin=review('normal')
                    assert not posts()
                    for _ in range(2):op('SUBMIT','normal',**pin)
                    if not maintenance: assert not until('normal','WAITING')['funds_reserved'] and not posts()
                    (out/'watch-release').touch()
                    wait_for(observed,lambda w:w and w["trusted"],seconds=20)
                    write_feed()
                    readers.append(subprocess.Popen([binary('reader'),'--config',out/'reader.json'],env=env))
                    def observe_order():
                        v=op("STATUS","normal")
                        print("waiting",v.get("state"),v.get("reason"),readers[-1].poll(),flush=True)
                        return v
                    current=wait_for(observe_order,lambda r:'CANCEL' in r.get('actions',[]) or r.get('state')=='REJECTED',seconds=20)
                    print('normal',current,flush=True)
                    assert current['funds_reserved'] and len(posts())==1
                    op('SUBMIT','normal',**pin)
                    op('SUBMIT','oversize',**review('oversize','60'))
                    assert not until('oversize','REJECTED')['funds_reserved']
                    row=current['orders'][0]
                    op('CANCEL','normal',order=row['id'],order_revision=row['revision'])
                    final=until('normal','CANCELED','CANCELLED')
                    assert not final['funds_reserved'] and len(posts())==1
                    assert [j["cancel"] for j in map(json.loads,(out/'peer.jsonl').read_text().splitlines()) if "cancel" in j]==[posts()[0]["id"]]
                    print('PASS delayed sync, duplicate, withdrawal, expiry, risk, cancellation',flush=True)
                    if small:
                        large=review('larger')
                        op('SUBMIT','larger',**large)
                        live=wait_for(lambda:op('STATUS','larger'),lambda x:'CANCEL' in x.get('actions',[]) or x.get('state')=='REJECTED',seconds=12)
                        assert live['funds_reserved'] and len(posts())==2,live
                        row=live['orders'][0]
                        op('CANCEL','larger',order=row['id'],order_revision=row['revision'])
                        second=until('larger','CANCELED','CANCELLED')
                        assert not second['funds_reserved']
                        if slow:
                            timing=[json.loads(x) for x in (out/"service-status.personal-timing.jsonl").read_text().splitlines()]
                            sent=[json.loads(x) for x in (out/"service-status.latency.jsonl").read_text().splitlines()]
                            print("details",timing,sent,flush=True)
                            if maintenance:
                                assert len(sent)==3 and sent[0]["first_write_mono_ns"] is None
                                sent=sent[1:]
                            assert len(sent)==2
                            assert any(x["connection_path"]=="STANDBY" for x in sent),sent
                            for item in sent:
                                a=next(x for x in timing if x["logical_order_id"]==item["logical_order_id"] and x["stage"]=="admission")
                                assert a["book_original_deadline_ns"]-a["order_created_ns"]<=150000000
                                assert item["allowance_ns"]>=350000000 and item["first_write_mono_ns"]<item["deadline_mono_ns"]
                                print("TIMING",item["connection_path"],item["allowance_ns"],item["connection_acquire_ns"],flush=True)
                        print("PASS first 0.10 then 5.00",flush=True)
                    # Include CLI startup, JSON I/O and authenticated control RPC on both paths.
                    samples={"account_status":[],"order_status":[]}
                    for i in range(32):
                        for label in (list(samples) if i%2 else list(reversed(samples))):
                            started=time.perf_counter_ns()
                            if label=="account_status":
                                v=control('--config',str(out/'control.json'),'--action','status')
                                assert 'auth_generation' in v
                            else:
                                v=op("STATUS","normal")
                                assert v["state"]==final["state"]
                            if i>=2:samples[label].append(time.perf_counter_ns()-started)
                    print("latency_ns",json.dumps(samples),flush=True)
                    assert final["orders"][0]["filled"]=="0"
                    # Peer acknowledged cancellation and its only order had no fills.
                    (out/"peer-tape").write_bytes(b"")
                    cutoff=time.time_ns()
                    save(out/'peer-state',dict(schema='myrmeon-account-witness/1',account=account,risk_domain=svc['domain']['risk_domain'],
                        venue='polymarket',product=product,cutoff_ns=cutoff,coverage=dict(from_ns=0,through_ns=cutoff,complete=True),
                        balances=[dict(asset=k,free=v,locked="0") for k,v in svc["balances"].items()],positions=[],settlements=[]))
                    readers[-1].terminate()
                    readers[-1].wait(5)
                    stop_test_supervisor(proc)
                    with (out/"supervisor.log").open("ab") as log:
                        proc=subprocess.Popen([binary("supervisor"),"--config",out/"supervisor.json"],env=env,cwd=out,stdout=log,stderr=log)
                    def restored():
                        assert proc.poll() is None
                        path=out/"service-ready.json"
                        return read(path) if path.exists() else {}
                    ready=wait_for(restored,lambda r:r.get("restore_epoch")== (3 if maintenance else 2)+(1 if handoff else 0)+(1 if end_crash else 0) and r.get("reconciled_in_memory"),seconds=30)
                    assert ready["stopped"]
                    recovered=until("normal",final["state"])
                    assert recovered["order_id"]==final["order_id"] and not recovered["funds_reserved"]
                    assert recovered["journal_sequence"]>=final["journal_sequence"]
                    op("SUBMIT","normal",**pin)
                    assert until("normal",final["state"])["order_id"]==final["order_id"]
                    if small:
                        assert until('larger',second['state'])['order_id']==second['order_id']
                    assert len(posts())==(2 if small else 1)
                    print("PASS killed owner, recovery, original id, no resend")
                    return
                match=wait_for(observed,lambda w:w and w["trusted"] and w["state"]=="MATCHED",seconds=22)
                assert not posts()
                print("PASS no strategy, no grants, no sends. First trusted cut",match["cut"],"elapsed_ms",(time.monotonic_ns()-started)/1e6)
                return
            result=cli['launch_reviewed'](out,dict(review_sha256=digest,book=terminal),dict(expires_at_ns=time.time_ns()+30000000000,
                single_execution_id='first',manifest_digest=digest,program_digest=grant['program_digest']))
            print(result['status'],flush=True)
            assert result['status']==('SERVICE_AUTHORIZED' if terminal else 'ARMED')
            expiry=(datetime.now(timezone.utc)+timedelta(minutes=10)).isoformat(timespec='seconds')
            if "--account-sync" in sys.argv:
                assert terminal and "--delay-watch" not in sys.argv
                def sync():
                    return read(out/"service-status.json")["responsibilities"]["risk"]["account_watch"]
                matched=wait_for(sync,lambda v:v["trusted"] and v["state"]=="MATCHED",seconds=14)
                assert not posts()
                print("PASS account synchronized before ticket activation",matched["cut"],flush=True)
            if '--expire-watch' in sys.argv:
                assert '--delay-watch' in sys.argv
                expiry=(datetime.now(timezone.utc)+timedelta(seconds=7)).isoformat(timespec='seconds')
            for i,req in enumerate(routes):
                if i or terminal:
                    intent=dict(kind='SINGLE_EXECUTION',order=req['program']['rules'][0]['action'],capital='18' if terminal else '6',expires_at=expiry,execution_id='example-'+str(i))
                    if dynamic:
                        intent=dict(intents[i],expires_at=expiry)
                    args=out,svc,intent,req,cli['authorization_expiry_ns'](expiry),sha256(str(i).encode()).hexdigest()
                    if repair:
                        try:
                            cli['ticket_floor_repair'](svc,intent)
                            raise AssertionError("missing explicit floor accepted")
                        except ValueError as exc:
                            assert "Conflicting limits" in str(exc)
                        intent["ticket_settings"]=dict(min_order_notional="1")
                    preview=cli['personal_book'](*args)
                    commit=cli['personal_book'](*args,submit=preview)
                    if dynamic and i:
                        assert preview['market_binding']['asset_id']==intent['asset_id'] and not preview['allocate']
                        reader=out/('reader_route'+str(i)+'.json')
                        readers.append(subprocess.Popen([binary('reader'),'--config',reader],env=env))
                    time.sleep(1)
                    save(out/'probe.json',dict(action='STATUS',execution_id=intent['execution_id']))
                    def receipt():
                        return control('--config',str(out/'control.json'),'--action','capital','--principal','private-operator','--request',str(out/'probe.json'))
                    if i==0 and '--delay-watch' in sys.argv:
                        time.sleep(2)
                        snapshot=receipt()
                        print('delayed watch',snapshot.get('state'),(snapshot.get('receipt') or {}).get('disposition'),flush=True)
                        assert 'watch_delayed' in (out/'peer.jsonl').read_text()
                        assert snapshot.get('state')=='AWAITING_ACCOUNT_SYNC' and not snapshot.get('receipt') and not posts(), snapshot
                        save(out/"view.json",dict(operation="STATUS",contract=preview["contract"]))
                        view=control("--config",str(out/"control.json"),"--action","operator-contract","--request",str(out/"view.json"))
                        assert view["ticket_wait"]=="AWAITING_ACCOUNT_SYNC" and not view["orders"]
                        print("before release",read(out/"service-status.json")["responsibilities"]["risk"]["account_watch"]["state"],flush=True)
                        if '--expire-watch' in sys.argv:
                            expired=wait_for(receipt,lambda x:x.get("state")=="EXPIRED_BEFORE_DISPATCH",seconds=10)
                            assert not expired.get("receipt") and not posts()
                            (out/'watch-release').touch()
                            wait_for(lambda:read(out/"service-status.json")["responsibilities"]["risk"]["account_watch"]["state"],
                                     lambda v:v=="MATCHED",seconds=19)
                            time.sleep(1)
                            assert not posts() and not receipt().get("receipt")
                            assert receipt()["state"]=="EXPIRED_BEFORE_DISPATCH"
                            print("PASS expired before account proof, no post after recovery",flush=True)
                            fresh_expiry=(datetime.now(timezone.utc)+timedelta(minutes=5)).isoformat(timespec="seconds")
                            fresh=dict(intent,execution_id="replacement",expires_at=fresh_expiry)
                            with patch.dict(cli["native"].__globals__,binary=lambda n:bins/(n+EXE),PROGRAM=Path(__file__).resolve().parents[1]/"release",document=lambda p:read(p.parent.parent/"templates"/p.name)):
                                _,replacement=cli["connection_plan"](fresh,dict(account_id=account,revision=1),time.time_ns()+30000000000,reuse=True)
                            retry=out,svc,fresh,replacement,cli["authorization_expiry_ns"](fresh_expiry),sha256(b"replacement").hexdigest()
                            next_preview=cli["personal_book"](*retry)
                            assert not next_preview["allocate"] and next_preview["generation"]==2
                            cli["personal_book"](*retry,submit=next_preview)
                            wait_for(posts,lambda rows:len(rows)==1,seconds=12)
                            time.sleep(1)
                            assert len(posts())==1
                            print("PASS new confirmed request after expiry")
                            return
                        (out/'watch-release').touch()
                    decision=wait_for(receipt,lambda x:bool(x.get("receipt")),seconds=12)['receipt']['disposition']
                    if limited and i==2:
                        assert decision==dict(code='CAPITAL_AUTHORIZATION',disposition='REJECTED') and len(posts())==2
                        print('PASS account cap, no third submission')
                        return
                    assert decision['disposition']=='ACCEPTED',decision
                wait_for(posts,lambda rows:len(rows)==i+1,seconds=10)
                print('verified post',posts()[-1]['asset'],flush=True)
                time.sleep(2 if terminal else 1)
            if resting:
                def operator(**kw):
                    save(out/"query.json",dict(contract=preview["contract"],**kw))
                    return control("--config",str(out/"control.json"),"--action","operator-contract","--command-id",uuid.uuid4().hex,"--request",str(out/"query.json"))
                fetch=lambda:operator(operation="STATUS")
                current=wait_for(fetch,lambda v:v["orders"] and v["orders"][0]["cancelable"],seconds=6)
                row=current["orders"][0]
                operator(operation="CANCEL",revision=current["revision"],order=row["id"],order_revision=row["revision"])
                final=wait_for(fetch,lambda v:v["orders"][0]["state"] in ("CANCELED","CANCELLED"),seconds=8)
                assert len(posts())==1 and not final["position_count"]
                assert [j["cancel"] for j in map(json.loads,(out/"peer.jsonl").read_text().splitlines()) if "cancel" in j]==[posts()[0]["id"]]
                print("PASS GTC and user cancel",final["balances"])
                return
            if terminal and not dynamic:
                assert [p["asset"] for p in posts()]==["512","512"] and posts()[1]["sale"]
                def status():
                    save(out/"query.json",dict(operation="STATUS",contract=preview["contract"]))
                    return control("--config",str(out/"control.json"),"--action","operator-contract","--request",str(out/"query.json"))
                final=wait_for(status,lambda v:not v["unsettled"] and v["position_count"]==0 and v["orders"] and v["orders"][0]["state"]=="FILLED",seconds=15)
                assert {b["asset"]:(b["free"],b["reserved"]) for b in final["balances"]}=={"pUSD":("24.6","0"),svc["base"]:("0","0")}
                print("PASS outcome roundtrip",final["balances"])
                return
            assert [p['asset'] for p in posts()]==list(assets)
            save(out/'status.json',dict(action='STATUS'))
            def balances():
                r=control('--config',str(out/'control.json'),'--action','capital','--principal','private-operator','--request',str(out/'status.json'))
                return sorted((b['strategy_id'],b['free_cash'],b['deployed_capital']) for b in r['capital']['allocations'])
            expected=[('book1','0.8','5'),('book2','1.9','4') if '--mixed' in sys.argv else ('book2','0.8','5')]
            if dynamic:
                expected=[('desk-tickets','3.5','14')]
                assert not read(out/'service.json')['domain']['spot_instruments']
            print(wait_for(balances,lambda b:b==expected,seconds=12))
            print('PASS three outcomes',flush=True)
            before=posts()
            refs=[None]+['desk-'+sha256(str(i).encode()).hexdigest()[:32] for i in (1,2)]
            if dynamic:
                refs[0]='desk-'+sha256(b'0').hexdigest()[:32]
            rows=[control('history-live',str(out),'orders','0','25',*([ref] if ref else []))['data'][0] for ref in refs]
            from decimal import Decimal
            wallet=Decimal(20)
            prev='0'*64
            claims=[]
            with (out/'peer-tape').open('x') as tape:
                for n,(item,row,req) in enumerate(zip(before,rows,routes,strict=True),1):
                    instrument=req['execution_scope']['instrument']
                    assert row['instrument']==instrument and row['id']==item['metadata'][2:]
                    qty=Decimal(item['shares'])
                    fee=Decimal(item['fee'])/1000000
                    cost=Decimal(item['principal'])/1000000
                    wallet-=cost+fee
                    claims.append(dict(asset=instrument,free=str(qty),locked='0'))
                    payload=dict(client_order_id=row['client_order_id'],venue_order_id=item['id'],
                        native_trade_id='137:'+item['tx']+':5',at_ns=item['at_ns'],side='BUY',qty=str(qty),
                        price=str(cost/qty),fee=str(fee),fee_asset='pUSD',instrument=instrument)
                    obj=dict(prev=prev,sequence=n,payload=payload)
                    prev=sha256(json.dumps(obj,sort_keys=True,separators=(',',':')).encode()).hexdigest()
                    print(json.dumps(dict(obj,digest=prev)),file=tape)
            assert wallet==Decimal('5.5' if '--mixed' in sys.argv else '4.4')
            cutoff=time.time_ns()
            save(out/'peer-state',dict(schema='myrmeon-account-witness/1',account=account,risk_domain=svc['domain']['risk_domain'],
                venue='polymarket',product=product,cutoff_ns=cutoff,coverage=dict(from_ns=0,through_ns=cutoff,complete=True),
                balances=[dict(asset='pUSD',free=str(wallet),locked='0'),*claims],positions=[],settlements=[]))
            for reader in readers:
                if reader.poll() is None: reader.terminate()
                reader.wait(6)
            stop_test_supervisor(processes[0])
            cli['resume_owner'](out)
            ready=read(out/'service-ready.json')
            print('restore',ready['restore_epoch'],ready['reconciled_in_memory'],ready['stopped'])
            assert ready['restore_epoch']==2 and ready['reconciled_in_memory'] and ready['stopped']
            assert balances()==expected
            assert posts()==before
            print('PASS restore without resend')
    except Exception:
        for name in ['service.log','worker.log','supervisor.log','reader.log','reader_route1.log','service-status.install-errors.log','service-status.recovery.json','supervisor-report.json']:
            if (out/name).exists(): print(name,(out/name).read_text(encoding="utf-8",errors="replace")[-600:].encode("ascii","replace"))
        if (out/'peer.jsonl').exists():
            print('peer errors',[r.get('error') for r in map(json.loads,(out/'peer.jsonl').read_text().splitlines()) if r.get('error')][-4:])
        raise
    finally:
        for reader in readers:
            if reader.poll() is None: reader.terminate()
            reader.wait(6)
        for p in processes:stop_test_supervisor(p)
        peer.terminate()
        peer.wait(6)

if __name__=='__main__':
    keep=_option('--keep-dir')
    if keep:
        folder=Path(keep)
        folder.mkdir(parents=True,exist_ok=True)
        with database(folder,Path(sys.argv[2])):
            exercise(folder,Path(sys.argv[1]))
    else:
        with tempfile.TemporaryDirectory() as folder:
            with database(Path(folder),Path(sys.argv[2])):
                exercise(Path(folder),Path(sys.argv[1]))
