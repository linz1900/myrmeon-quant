"""Disposable expired-owner migration against an isolated loopback journal.
Args: program directory, control exe, postgres bin, runtime unit-test exe.
The launch hook captures the reviewed configuration. No account or strategy is started.
"""
import json, os, sys, tempfile, subprocess
from pathlib import Path
from unittest.mock import patch
from check_live_connect import cli, installed, control, operator_module, real
from check_supervised_execution import database, read, save

def rejected(fn, reason):
    try:
        fn()
    except ValueError as exc:
        assert reason in str(exc),exc
        return
    raise AssertionError(reason)

def migration(root, db, tester):
    pg=read(root/'test.json')['pg']
    cursor=db.cursor()
    cursor.execute("CREATE SCHEMA myrmeon_journal")
    cursor.execute("""CREATE TABLE myrmeon_journal.journal_events(
        stream_id text NOT NULL, epoch bigint NOT NULL, sequence bigint NOT NULL, event_id text NOT NULL,
        event_type text NOT NULL, payload jsonb NOT NULL, logical_run text NOT NULL,
        auth_generation bigint NOT NULL, financial_revision bigint NOT NULL,
        recorded_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY(stream_id,epoch,sequence))""")
    cursor.execute("""CREATE TABLE myrmeon_journal.journal_streams(
        stream_id text NOT NULL, epoch bigint NOT NULL, durable_prefix bigint NOT NULL, durable_digest text NOT NULL,
        updated_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY(stream_id,epoch))""")

    def watermark(prefix, digest):
        cursor.execute("""INSERT INTO myrmeon_journal.journal_streams(stream_id,epoch,durable_prefix,durable_digest)
            VALUES ('domain:unused',1,%s,%s)""", (prefix,digest))

    def uncommitted_event():
        cursor.execute("""INSERT INTO myrmeon_journal.journal_events(
            stream_id,epoch,sequence,event_id,event_type,payload,logical_run,auth_generation,financial_revision)
            VALUES ('domain:unused',1,1,%s,'STOP_EFFECTIVE','{}','demo',1,0)""", ("0"*64,))
    old=dict(mode='LIVE',timeline='unused',boot_file=str(root/'boot'),domain=dict(venue='polymarket',
        account='mock',product='PREDICTION_CLAIM',risk_domain='unused'),execution_authorizations=[dict(expires_at_ns=1)],
        venue=dict(credential_ref='mock',credential_revision=1),fee_bps=1000,recovery=dict(pg=pg))
    retired="--refused" in sys.argv
    wallet="--wallet" in sys.argv
    if retired:
        old["domain"].update(domain_id="unused", instrument="claim")
        old.update(quote="pUSD", allocations=[])
        old.update(logical_run="demo",inventory=[],capital=dict(cap="0.05"),limits=dict(min_order_notional="0",max_order_notional="0.05",max_in_flight_notional="0.05",price_band_bps=500,max_open_orders=1),
            execution_risk=dict(manual_operator="operator-test", account_watch=True),
            execution_authorizations=[dict(schema="myrmeon-strategy-execution-authorization/1",
                strategy_id="single-order", strategy_version="v1", auth_generation=1, max_order_deadline_ns=100,
                single_execution=dict(principal="private-operator",id="single"), manifest_digest="1"*64,
                program_digest="2"*64, authorization_ref="operator-test", expires_at_ns=2000000)])
        if wallet:
            old["domain"]["domain_id"] = "personal-lane"
            # Legacy explicit-false identity. Removing this key changes the original approval.
            old.update(execution_authorizations=[],allocations=[dict(strategy="desk-tickets",amount="20",asset="pUSD")],
                       capital_management=False,execution_risk=dict(manual_operator="personal-order-v1",account_watch=True))
            old["limits"].update(price_band_bps=275,max_open_orders=7,max_order_notional="31",max_in_flight_notional="47")
            old["capital"]["cap"]="51"
    save(root/'expired.json',old)
    profile=root/'isolated-operator'
    subprocess.run([tester,'--ignored','--exact','credentials::tests::seed_unused_owner_fixture'],
                   env=dict(os.environ,MYRMEON_UNUSED_TEST_ROOT=str(root),MYRMEON_TEST_APPROVED_ORIGINAL="0",
                            LOCALAPPDATA=str(profile),XDG_DATA_HOME=str(profile)),check=True)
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
        elif (exe,cmd[0]) not in (("myrmeon-control","validate-lane"),("myrmeon-reader","--polymarket-claims")):
            raise AssertionError("Unexpected native operation")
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
        assert service["execution_authorizations"] == [] and "capital_management" not in service
        assert service["execution_risk"]["manual_operator"] == "personal-order-v1"
        assert not (lane/"worker.json").exists() and not (lane/"launch.json").exists()
        if retired:
            assert service["limits"]==old["limits"] and service["capital"]["cap"]==old["capital"]["cap"]
        assert cli.decimal_cash(service["allocations"][0]["amount"])==(20 if wallet or not retired else cli.decimal_cash("0.05"))
        return dict(status='CAPTURED')
    with patch.dict(os.environ,dict(LOCALAPPDATA=str(profile),XDG_DATA_HOME=str(profile))),patch.object(cli,'native',local),patch.object(cli,'launch_reviewed',capture):
        assert cli.live_account(old['domain'],'mock')["live_enabled"]
        if retired:
            events = json.loads((root / "rejected.json").read_text(encoding="utf-8"))
            assert len(events) == 5
            watermark(len(events),events[-1]["event_id"])
            def binding():
                return real("myrmeon-control", "credentials", "inspect-binding",
                            request=dict(account_id="mock", expected_revision=1, service_config=str(previous)))["state"]
            def history():
                cursor.execute("""SELECT sequence, event_type, payload::text FROM myrmeon_journal.journal_events
                    WHERE stream_id='domain:unused' ORDER BY sequence""")
                return [(n, kind, json.loads(payload)) for n, kind, payload in cursor.fetchall()]
            for n, payload in enumerate(events, 1):
                kind = payload["type"]
                cursor.execute("""INSERT INTO myrmeon_journal.journal_events(
                    stream_id,epoch,sequence,event_id,event_type,payload,logical_run,auth_generation,financial_revision)
                    VALUES ('domain:unused',1,%s,%s,%s,%s::jsonb,%s,%s,%s)""",
                    (n, payload["event_id"], kind, json.dumps(payload), payload["logical_run"],
                     payload["auth_generation"], payload["financial_revision"]))
            baseline = history()
            assert [n for n, _, _ in baseline] == list(range(1,6))
            assert baseline[-1][1] == "STOP_EFFECTIVE"
            assert binding() == "EXPIRED_REJECTED"
            # Change only the stored columns. Keep every JSON envelope and its digest intact.
            for key in ("event_id", "auth_generation", "financial_revision"):
                value = events[1][key]
                changed = "0"*64 if key == "event_id" else value + 1
                statement = f"UPDATE myrmeon_journal.journal_events SET {key}=%s WHERE sequence=2"
                cursor.execute(statement, (changed,))
                assert binding() == "OWNED", key
                cursor.execute(statement, (value,))
                assert binding() == "EXPIRED_REJECTED", key
            cursor.execute("UPDATE myrmeon_journal.journal_streams SET durable_digest=%s", (events[0]["event_id"],))
            assert binding() == "OWNED"
            cursor.execute("UPDATE myrmeon_journal.journal_streams SET durable_digest=%s", (events[-1]["event_id"],))
            assert binding() == "EXPIRED_REJECTED"
            if wallet:
                assert all(row["domain_id"] == old["domain"]["risk_domain"] != old["domain"]["domain_id"]
                           for _, _, row in baseline)
                assert [kind for _, kind, _ in baseline[:4]] == ["PERSONAL_REQUEST_CHANGED"] * 4
                assert [row["payload"]["request"] for _, _, row in baseline[:4]] == ["WAITING","REJECTED"] * 2
                for change in (dict(request="WAITING"), dict(request="ADMITTED"), dict(approved=True)):
                    updated = dict(baseline[3][2]["payload"], **change)
                    cursor.execute("""UPDATE myrmeon_journal.journal_events SET payload=jsonb_set(payload,
                        '{payload}', %s::jsonb) WHERE sequence=4""", (json.dumps(updated),))
                    assert binding() == "OWNED"
                cursor.execute("UPDATE myrmeon_journal.journal_events SET payload=%s::jsonb WHERE sequence=4",
                               (json.dumps(baseline[3][2]),))
            else:
                assert [kind for _, kind, _ in baseline[:4]] == ["CAPITAL_MANAGEMENT_INSTALLED"]*3 + ["DECISION_REJECTED"]
                assert [row["payload"]["command"]["action"] for _, _, row in baseline[:3]] == [
                    "AUTHORIZE","ALLOCATE","ACTIVATE_CONTRACT"]
                for change in (dict(schema="myrmeon-capital-management/4"), dict(command=dict(action="ALLOCATE")),
                               dict(effect=dict(events[1]["payload"]["effect"], source_debit="0.05"))):
                    updated = dict(events[1]["payload"], **change)
                    cursor.execute("""UPDATE myrmeon_journal.journal_events SET payload=jsonb_set(payload,
                        '{payload}', %s::jsonb) WHERE sequence=2""", (json.dumps(updated),))
                    assert binding() == "OWNED"
                cursor.execute("""UPDATE myrmeon_journal.journal_events SET payload=jsonb_set(payload,
                    '{payload}', %s::jsonb) WHERE sequence=2""", (json.dumps(events[1]["payload"]),))
            assert history() == baseline and binding() == "EXPIRED_REJECTED"
            r=review()
            assert r["status"] == "REVIEW_REQUIRED" and r["account_only"]
            # Keep the event index and envelope consistent during the mutation.
            cursor.execute("""UPDATE myrmeon_journal.journal_events SET event_type='ORDER_SENT',
                payload=jsonb_set(payload,'{type}',to_jsonb('ORDER_SENT'::text)) WHERE sequence=1""")
            assert binding() == "OWNED"
            rejected(lambda:confirm(r),'Original owner retained')
            assert not calls and not workers and previous.read_bytes() == before
            cursor.execute("UPDATE myrmeon_journal.journal_events SET event_type=%s,payload=%s::jsonb WHERE sequence=1",
                           (baseline[0][1], json.dumps(baseline[0][2])))
            assert history() == baseline and binding() == "EXPIRED_REJECTED"
            r=review()
            assert confirm(r)['status']=='CAPTURED'
            rejected(lambda:confirm(r),'Already submitted')
            assert binding() == "OTHER"
            assert len(workers)==len(calls)==1 and previous.read_bytes()==before and history()==baseline
            print("PASS", "wallet" if wallet else "ticket", "five closed events, changed history blocked, one replacement")
            return None
        watermark(1,"0"*64)
        rejected(review,'LIVE_OWNER_JOURNAL_RECOVERY_REQUIRED')
        cursor.execute("TRUNCATE myrmeon_journal.journal_streams")
        uncommitted_event()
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
        uncommitted_event()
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
            migration(root, db,Path(sys.argv[2]))
