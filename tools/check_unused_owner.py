"""Disposable expired-owner migration and local execution.
Args: program directory, control exe, postgres bin, runtime unit-test exe.
The synthetic LIVE profile is never started. Only its reviewed strategy runs
under LIVE_CONTROLLED on the independent local TLS peer.
"""
import hashlib, json, os, sys, tempfile, subprocess
from pathlib import Path
from unittest.mock import patch
from check_live_connect import cli, installed, control, operator_module, real
from check_supervised_execution import database, read, save
from check_owner_claims import exercise

def rejected(fn, reason):
    try:
        fn()
    except ValueError as exc:
        assert reason in str(exc),exc
        return
    raise AssertionError(reason)

def legacy_postings():
    """One-sided events for a historic, expired single-execution refusal."""
    book = dict(allocation_id="original", strategy_id="desk-tickets")
    grant = dict(grant_id="old", grant_generation=1)
    limit = dict(max_principal="0.05", allow_additional_principal=False)
    authorize = dict(grant, command_id="authorize", action="AUTHORIZE", principal="private-operator",
                     credential_binding="1"*64, principal_limit="0.05", expires_at_ms=2,
                     max_reinvest_bps=0, task_limits=dict(desktop=limit))
    allocate = dict(grant, **book, command_id="allocate", action="ALLOCATE", task_id="desktop",
                    amount="0.05", allow_additional_principal=False)
    contract = dict(book, contract_id="one", generation=1, kind="SINGLE_EXECUTION",
                    execution_id="single", expires_at_ms=2, manifest_digest="2"*64, program_digest="3"*64,
                    definition={}, config_digest=hashlib.sha256(b"{}").hexdigest())
    activate = dict(grant, command_id="activate", action="ACTIVATE_CONTRACT", contract=contract)
    row = dict(book, task_id="desktop", principal="0.05", allow_additional_principal=False,
               retained_profit="0", reinvested_profit="0", profit_high_water="0", settlement_sequence=0)
    effect = dict(remaining_principal="0", affected_allocations=[row])
    for command, posting in [
        (authorize, dict(remaining_principal="0.05", affected_allocations=[])),
        (allocate, effect),
        (activate, dict(effect, contract_id="one", contract_generation=1, execution_id="single")),
    ]:
        yield dict(schema="myrmeon-capital-management/1", account="mock", venue="polymarket",
                   product="PREDICTION_CLAIM", settlement_asset="pUSD", authority_time_ms=1,
                   command=command, effect=posting)


def migration(root, db, tester):
    pg=read(root/'test.json')['pg']
    cursor=db.cursor()
    cursor.execute("CREATE SCHEMA myrmeon_journal")
    cursor.execute("CREATE TABLE myrmeon_journal.journal_events(stream_id text)")
    cursor.execute("CREATE TABLE myrmeon_journal.journal_streams(stream_id text, durable_prefix bigint)")
    old=dict(mode='LIVE',timeline='unused',boot_file=str(root/'boot'),domain=dict(venue='polymarket',
        account='mock',product='PREDICTION_CLAIM',risk_domain='unused'),execution_authorizations=[dict(expires_at_ns=1)],
        venue=dict(credential_ref='mock',credential_revision=1),fee_bps=1000,recovery=dict(pg=pg))
    retired="--refused" in sys.argv
    wallet="--wallet" in sys.argv
    if retired:
        old["domain"]["domain_id"]="test"
        old.update(logical_run="demo",inventory=[],capital=dict(cap="0.05"),limits=dict(min_order_notional="0",max_order_notional="0.05",max_in_flight_notional="0.05",price_band_bps=500,max_open_orders=1),
            execution_risk=dict(manual_operator="test"),execution_authorizations=[dict(strategy_id="single-order",single_execution=dict(principal="private-operator"),authorization_ref="test",expires_at_ns=1)])
        if wallet:
            # Legacy explicit-false identity. Removing this key changes the original approval.
            old.update(execution_authorizations=[],allocations=[dict(strategy="desk-tickets",amount="20",asset="pUSD")],
                       capital_management=False,execution_risk=dict(manual_operator="personal-order-v1",account_watch=True))
            old["limits"].update(price_band_bps=275,max_open_orders=7,max_order_notional="31",max_in_flight_notional="47")
            old["capital"]["cap"]="51"
        cursor.execute("ALTER TABLE myrmeon_journal.journal_events ADD epoch bigint DEFAULT 1, ADD sequence bigint, ADD event_type text, ADD logical_run text DEFAULT 'demo', ADD payload jsonb")
        cursor.execute("ALTER TABLE myrmeon_journal.journal_streams ADD epoch bigint DEFAULT 1")
    save(root/'expired.json',old)
    subprocess.run([tester,'--ignored','--exact','credentials::tests::seed_unused_owner_fixture'],
                   env=dict(os.environ,MYRMEON_UNUSED_TEST_ROOT=str(root)),check=True)
    profile=root/'isolated-operator'
    assert (profile/'Myrmeon-credentials/catalogue.sec').exists()
    config=root/'config'
    legacy=config/'live/owner-mock'
    failed=legacy/('a'*24)
    approved=legacy/'original-expired-no-launch'
    failed.mkdir(parents=True)
    approved.mkdir()
    save(config/'pg.json',pg)
    save(failed/'service.json',dict(old,fee_bps=0))
    save(failed/'launch.json',dict(review='older'))
    previous=approved/'service.json'
    save(previous,old)
    before=previous.read_bytes()
    op=operator_module.PersonalOperator(config,installed)
    op.cli=lambda:cli
    data=dict(private_authentication=dict(status='OBSERVED'),
        balances=dict(status='OBSERVED',data=dict(decimals=6,collateral_base_units='20000000')),
        open_orders=dict(status='OBSERVED',data=[],coverage='COMPLETE_OPEN_ORDERS'))
    calls=[]
    def local(exe,*cmd,request=None,**kw):
        if cmd==('credentials','read','mock'):
            return dict(account_id='mock',credential_revision=1,binding_comparison='MATCH',
                        local_live_sending_approval=True,readings=data)
        if cmd[:1]==('credentials',):
            assert cmd[1] in ('status','inspect-binding','inspect-live','authorize-live')
            if cmd[1]=='authorize-live':
                assert request['initial_or_same'] and request['replace_unused']['service_config']==str(previous)
                calls.append(request)
        return real(exe,*cmd,request=request,**kw)
    intent=dict(kind='SINGLE_EXECUTION',execution_id='first',capital='6',max_order='6',
        order=dict(side='BUY',order_type='FAK',total_pusd='5.5',price='0.5'),
        expires_at='2031-01-01T01:00:00+08:00',tick_size='0.01',fee_upper_bps=1000,
        market=dict(version='v2',id='512',conditionId='0x'+format(512,'064x'),
                    positionIds=['512','513'],negRisk=False,outcomes='["Yes","No"]'),asset_id='512',outcome='Yes')
    def review():
        return op.review(intent,'mock','zh')
    def confirm(r):
        return op.confirm(r['id'],r['review_sha256'])
    workers=[]
    def capture(lane,result,grant):
        assert read(lane/'service.json')['mode']=='LIVE'
        service=read(lane/'service.json')
        workers.append(service)
        assert not service["execution_authorizations"]
        if retired:
            assert service["limits"]==old["limits"] and service["capital"]["cap"]==old["capital"]["cap"]
        assert cli.decimal_cash(service["allocations"][0]["amount"])==(20 if wallet or not retired else cli.decimal_cash("0.05"))
        return dict(status='CAPTURED')
    with patch.dict(os.environ,dict(LOCALAPPDATA=str(profile),XDG_DATA_HOME=str(profile))),patch.object(cli,'native',local),patch.object(cli,'launch_reviewed',capture):
        assert cli.live_account(old['domain'],'mock')["live_enabled"]
        if retired:
            cursor.execute("INSERT INTO myrmeon_journal.journal_streams VALUES ('domain:unused',5)")
            events = [("CAPITAL_MANAGEMENT_INSTALLED", event) for event in legacy_postings()]
            events.extend([("DECISION_REJECTED", {}), ("STOP_EFFECTIVE", {})])
            for n, (kind, event) in enumerate(events, 1):
                payload = dict(domain_id="test", sequence=n, type=kind, payload=event)
                cursor.execute("""INSERT INTO myrmeon_journal.journal_events(stream_id,sequence,event_type,payload)
                    VALUES ('domain:unused',%s,%s,%s::jsonb)""", (n, kind, json.dumps(payload)))
            if wallet:
                cursor.execute("""UPDATE myrmeon_journal.journal_events SET event_type='PERSONAL_REQUEST_CHANGED',
                    payload=payload||jsonb_build_object('type','PERSONAL_REQUEST_CHANGED','payload',
                    jsonb_build_object('request',CASE WHEN sequence%2=1 THEN 'WAITING' ELSE 'REJECTED' END,
                    'terms',jsonb_build_object('request_id',((sequence+1)/2)::text))) WHERE sequence<5""")
            else:
                def binding():
                    return real("myrmeon-control", "credentials", "inspect-binding",
                                request=dict(account_id="mock", expected_revision=1, service_config=str(previous)))["state"]
                assert binding() == "EXPIRED_REJECTED"
                for change in (dict(schema="myrmeon-capital-management/4"), dict(command=dict(action="ALLOCATE")),
                               dict(effect=dict(events[1][1]["effect"], source_debit="0.05"))):
                    updated = dict(events[1][1], **change)
                    cursor.execute("""UPDATE myrmeon_journal.journal_events SET payload=jsonb_set(payload,
                        '{payload}', %s::jsonb) WHERE sequence=2""", (json.dumps(updated),))
                    assert binding() == "OWNED"
                cursor.execute("""UPDATE myrmeon_journal.journal_events SET payload=jsonb_set(payload,
                    '{payload}', %s::jsonb) WHERE sequence=2""", (json.dumps(events[1][1]),))
            r=review()
            cursor.execute("UPDATE myrmeon_journal.journal_events SET event_type='ORDER_SENT' WHERE sequence=1")
            rejected(lambda:confirm(r),'Original owner retained')
            cursor.execute("UPDATE myrmeon_journal.journal_events SET event_type=payload->>'type' WHERE sequence=1")
            r=review()
            assert confirm(r)['status']=='CAPTURED'
            assert len(calls)==1 and previous.read_bytes()==before
            print("PASS rejected-only migration, changed journal blocks confirmation, one replacement")
            return None
        cursor.execute("INSERT INTO myrmeon_journal.journal_streams VALUES ('domain:unused',1)")
        rejected(review,'LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED')
        cursor.execute("TRUNCATE myrmeon_journal.journal_streams")
        cursor.execute("INSERT INTO myrmeon_journal.journal_events VALUES ('domain:unused')")
        rejected(review,'LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED')
        cursor.execute("TRUNCATE myrmeon_journal.journal_events")
        save(previous,dict(old,fee_bps=1))
        rejected(review,'Cannot identify')
        save(previous,old)
        save(failed/'service.json',old)
        rejected(review,'Cannot identify')
        save(failed/'service.json',dict(old,fee_bps=0))
        print('PASS durable history, pending events, altered approval, ambiguous owner',flush=True)
        r=review()
        assert "迁移原账户" in r["summary"]
        data['open_orders']['data']=[dict(id='outside')]
        rejected(lambda:confirm(r),'Reconcile open orders')
        data['open_orders']['data']=[]
        r=review()
        cursor.execute("INSERT INTO myrmeon_journal.journal_events VALUES ('domain:unused')")
        rejected(lambda:confirm(r),'LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED')
        cursor.execute("TRUNCATE myrmeon_journal.journal_events")
        first,second=review(),review()
        assert not calls and not workers
        assert confirm(first)['status']=='CAPTURED'
        rejected(lambda:confirm(first),'Already submitted')
        rejected(lambda:confirm(second),'Original owner retained')
        assert len(workers)==len(calls)==1 and previous.read_bytes()==before
        print('PASS one confirmation, superseded preview, unchanged old evidence, no replay',flush=True)
    cursor.execute('DROP SCHEMA myrmeon_journal CASCADE')
    return None

if __name__=='__main__':
    with tempfile.TemporaryDirectory() as folder:
        root=Path(folder)
        with database(root,Path(sys.argv[1])) as db:
            worker=migration(root, db,Path(sys.argv[2]))
            if worker: exercise(root,control.parent,worker)
