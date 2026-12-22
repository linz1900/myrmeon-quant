"""Run only against the controlled Binance TLS peer and a disposable PostgreSQL."""
from check_supervised_retirement import Retirement, ObservedPeer, wait_for
import json, os, sys, time, tempfile, secrets, subprocess
from pathlib import Path
from decimal import Decimal
from hashlib import sha256
from check_supervised_execution import EXE, cli, database, demo, read, save, supervised, stop_test_supervisor
from unittest.mock import patch
from types import SimpleNamespace
from datetime import datetime, timezone, timedelta

class Peer(ObservedPeer):
    def balances(self):
        size=Decimal(0)
        cash=Decimal(10000)
        for order,fills in self.orders.values():
            for f in fills:
                q=Decimal(f['qty'])*(1 if order['side']=='BUY' else -1)
                size+=q
                cash-=q*Decimal(f['price'])+Decimal(f['commission'])
        return size,cash,Decimal(0)
    def holdings(self):
        _,cash,_=self.balances()
        rows=[dict(asset="USDT",free=format(cash,'f'),locked="0")]
        for symbol in getattr(self,'symbols',('BTCUSDT',)):
            qty=sum((Decimal(f['qty'])*(1 if r['side']=='BUY' else -1)
                     for r,fs in self.orders.values() if r['symbol']==symbol for f in fs),Decimal(0))
            rows.append(dict(asset=symbol[:-4],free=format(qty,'f'),locked="0"))
        return rows
    def route(self,method,path,params):
        if method=='GET' and path=='/api/v3/openOrders':
            return 200,[dict(row) for row,_ in list(self.orders.values()) if row['status']=='NEW' and params.get('symbol',row['symbol'])==row['symbol']]
        if method=='GET' and path=='/api/v3/account':
            return 200,dict(uid=7819,accountType='SPOT',canTrade=True,balances=self.holdings())
        if path=='/api/v3/order' and method=='POST' and params['timeInForce']=='GTC':
            client=params['newClientOrderId']
            assert client not in self.submitted
            self.submitted.add(client)
            row=dict(symbol=params["symbol"],clientOrderId=client,orderId=9000+len(self.submitted),
                origQty=params['quantity'],executedQty='0',price=params['price'],side=params['side'],type='LIMIT',
                timeInForce='GTC',status='NEW',transactTime=int(time.time()*1000))
            self.orders[client]=(row,[])
            return 200,dict(row,fills=[])
        if path=='/api/v3/order' and method=='DELETE':
            key=params['origClientOrderId']
            row,_=self.orders[key]
            assert row['status']=='NEW' and not self.cancelled.is_set()
            row.update(status='CANCELED')
            self.cancelled.set()
            return 200,dict(row,origClientOrderId=key,clientOrderId=params['newClientOrderId'])
        if path=='/api/v3/account/commission':
            return 200,dict(symbol=params["symbol"],discount=dict(enabledForAccount=False,enabledForSymbol=False))
        return super().route(method,path,params)

def witness(out,svc,peer):
    # Derive the complete test evidence only from the isolated exchange.
    domain=svc['domain']
    with peer.lock:
        qty,wallet,_=peer.balances() if domain['product']=='SPOT' else (None,peer.snapshot()[0],None)
        cutoff=time.time_ns()
        statement=dict(schema='myrmeon-account-witness/1',account=domain['account'],risk_domain=domain['risk_domain'],
            venue=domain['venue'],product='SPOT',cutoff_ns=cutoff,coverage=dict(from_ns=0,through_ns=cutoff,complete=True),
            balances=peer.holdings(),
            positions=[],settlements=[])
        if domain['product']=='PERP':
            statement.update(product='PERP',positions=peer.axes())
        save(out/'peer-account.json',statement)
        prev='0'*64
        with (out/'peer-trades.jsonl').open('x') as tape:
            for n,(row,(trade,)) in enumerate(peer.orders.values(),1):
                payload=dict(client_order_id=row['clientOrderId'],venue_order_id=str(row['orderId']),
                    native_trade_id=str(trade['id']),at_ns=trade['time']*1000000,side=row['side'],qty=trade['qty'],
                    price=trade['price'],fee=trade['commission'],fee_asset=trade['commissionAsset'],instrument=row['symbol'])
                obj=dict(prev=prev,sequence=n,payload=payload)
                prev=sha256(json.dumps(obj,sort_keys=True,separators=(',',':')).encode()).hexdigest()
                print(json.dumps(dict(obj,digest=prev)),file=tape)

def check(args,root):
    retire=Retirement('full')
    retire.peer=Peer
    from check_personal_contract import FixtureProcess
    def projection(lane,service,**kwargs):
        assert lane==root/"SPOT-graph" and service==read(lane/"service.json")
        assert service["mode"]=="LIVE_CONTROLLED" and service["venue"]["adapter"]=="BINANCE_NATIVE_LOOPBACK"
        assert service["venue"]["addr"].startswith("127.0.0.1:")
        grant,=service["execution_authorizations"]
        assert grant["strategy_id"]=="s" and "single_execution" not in grant
        return cli["review_components"](service,dict(funding_source=None,strategy_grants=[grant],
            manual_operator=grant["authorization_ref"],required_components=["journal","service","reader","worker"]))
    with patch.object(subprocess,"Popen",FixtureProcess), patch.dict(cli['native'].__globals__,inspect_components=projection), \
            supervised(args,root,'SPOT','graph',retirement=retire) as (out,peer,p,result,count,control,env):
        print(result['status'],flush=True)
        assert p.poll() is None and result['status']=='SERVICE_AUTHORIZED'
        svc=read(out/'service.json')
        assert svc['mode']=='LIVE_CONTROLLED' and peer.address.startswith('127.0.0.1:')
        with patch.dict(os.environ,env),patch.dict(cli['native'].__globals__,binary=lambda n:args.bin_dir/(n+EXE)):
            cfg = str(out/'control.json')
            def call(action, payload):
                save(out/'probe.json',payload)
                return control('--config',cfg,'--action',action,*(['--principal','private-operator'] if action=='capital' else []),'--request',str(out/'probe.json'),'--command-id',secrets.token_hex(16))
            def state():
                return call('capital',dict(action='STATUS'))['capital']
            def view(contract):
                return call('operator-contract',dict(operation='STATUS',contract=contract))
            def history(contract=None):
                return control('history-live',str(out),'orders','0','25',*([contract] if contract else []))['data']
            expiry=(datetime.now(timezone.utc)+timedelta(minutes=10)).isoformat(timespec='seconds')
            w=read(out/'worker.json')
            scope={k:w[k] for k in ('instrument','venue','product')}
            # A second continuous strategy receives its own draw exactly once.
            # Manual GTC submission and cancellation use check_terminal.py and
            # check_manual_coexistence.py. This path never creates a ticket.
            rules=retire.rules("SPOT")[:1]
            rules[0]['when']['items'][0]['right']=demo.constant(110)
            rules[0]['when']['items'].append(cli['compare'](dict(kind='BEST_BID'),'EQ','103'))
            intent=dict(kind='CONTINUOUS',capital='2000',expires_at=expiry)
            target='ETHUSDT' if args.second_spot else scope['instrument']
            plan=cli['compose']('extra',dict(scope,instrument=target),dict(w['source_bindings'][0],instrument=target),rules)
            req=cli['native']("myrmeon-replay","--research",request=dict(plan,action="compose"))['request']
            values=out,svc,intent,req,cli['authorization_expiry_ns'](expiry),sha256(b'extra').hexdigest()
            preview=cli['personal_book'](*values)
            ref=preview['contract']
            assert preview['allocate'] and preview['renew']
            assert cli['personal_book'](*values,submit=preview)['status']=='CONTRACT_COMMITTED'
            wait_for(lambda:len(peer.orders),lambda count:count==2,seconds=12)
            wait_for(lambda:history(ref),lambda rows:len(rows)==1 and rows[0]["filled_qty"]=="1")
            assert len(history())==1 and len(peer.submitted)==2
            try:
                cli['personal_book'](*values,submit=preview)
            except ValueError as error:
                assert 'cannot be overwritten' in str(error),error
            else:
                raise AssertionError("duplicate activation accepted")
            primary=history()[0]['client_order_id']
            extra=history(ref)[0]['client_order_id']
            assert primary!=extra and peer.orders[extra][0]['symbol']==target
            book,=state()['allocations']
            assert book['strategy_id']=='extra' and book['principal']=='2000'
            row,trades=peer.orders[extra]
            spent=sum(Decimal(f['price'])*Decimal(f['qty']) for f in trades)
            fees=sum(Decimal(f['commission']) for f in trades)
            assert Decimal(book['deployed_capital'])==spent
            assert Decimal(book['free_cash'])+spent+fees==Decimal(book['principal'])
            if args.shared_exit:
                # The third send is the exit. The generic peer half-fills its
                # third IOC by default, but this scenario requires a full exit.
                peer.full_third=True
                original=svc['execution_risk']['manual_operator']
                before_exit=view(original)
                assert before_exit['exit_supported'] and not view(ref)['exit_supported']
                call('operator-contract',dict(operation='CLOSE_AND_STOP',contract=original,revision=before_exit['revision']))
                closed=wait_for(lambda:view(original),lambda v:v['stopped'] and v['retirement_verified'],seconds=32)
                assert closed['position_count']==0 and not view(ref)['stopped']
                assert len(peer.submitted)==3 and view(ref)['position_count']==1
                holdings={row["asset"]:Decimal(row["free"]) for row in peer.holdings() if row["asset"]!="USDT"}
                assert holdings==({"BTC":0,"ETH":1} if args.second_spot else {"BTC":1}),holdings
            stop=control('--config',cfg,'--action','stop','--strategy','extra','--command-id',secrets.token_hex(16),'--reason','manual strategy stop')
            assert stop['status']=='STOPPED' and stop['strategy_stopped'] and not stop['gateway_stopped'],stop
            assert view(ref)['stopped']
            final=state()
            before=len(peer.submitted)
            assert before==2+int(args.shared_exit)
            assert len(final['allocations'])==1
            stop_test_supervisor(p)
            witness(out,svc,peer)
            restarted=[]
            orig=subprocess.Popen
            def spawn(cmd,*a,**kw):
                child=orig(cmd,*a,**kw)
                if Path(cmd[0]).stem=='myrmeon-supervisor':
                    restarted.append(child)
                return child
            try:
                with patch.object(subprocess,'Popen',spawn):
                    try:
                        cli['resume_owner'](out)
                    except ValueError:
                        report=read(out/'supervisor-report.json')
                        print('recovery',report['state'],{k:(v.get('status'),v.get('detail'),v.get('restore_reason')) for k,v in report['components'].items()},flush=True)
                        raise
                assert len(restarted)==1
                ready=read(out/'service-ready.json')
                print('restart',ready['restore_epoch'],ready['reconciled_in_memory'],flush=True)
                if not ready['reconciled_in_memory']:
                    print('restore error',str(read(out/'service-status.recovery.json'))[:1300],flush=True)
                assert ready['restore_epoch']==2 and ready['reconciled_in_memory'] and ready['stopped']
                recovered=wait_for(lambda:view(ref),lambda v:v['restored'])
                assert recovered['stopped'] and not recovered['lease_active'] and recovered['position_count']==1
                for field in ('allocations','contracts'):
                    def projection(rows):
                        return sorted([(r['strategy_id'],r.get('contract_id'),r.get('free_cash'),r.get('deployed_capital')) for r in rows])
                    assert projection(state()[field])==projection(final[field])
                assert len(peer.submitted)==before and len(history(ref))==1
                print('PASS',len(peer.submitted),len(peer.orders),peer.balances(),flush=True)
            finally:
                for child in restarted:
                    stop_test_supervisor(child)

if __name__=='__main__':
    if set(sys.argv[3:])-{"--exit","--second"}:
        raise SystemExit("Usage: check_owner_reuse.py BIN PG [--second] [--exit]. Use check_terminal.py for direct orders.")
    args=SimpleNamespace(bin_dir=Path(sys.argv[1]).resolve(),pg_bin=Path(sys.argv[2]),pool_fixture=True,shared_exit='--exit' in sys.argv,second_spot='--second' in sys.argv)
    with tempfile.TemporaryDirectory() as folder:
        with database(Path(folder),args.pg_bin):
            check(args,Path(folder))
