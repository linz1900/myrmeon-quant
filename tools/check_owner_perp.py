"""Two one-way instruments and one disposable controlled USD-M account."""
from check_owner_reuse import *
from check_supervised_execution import NativePeer

class Wallet(NativePeer):
    def executed_quantity(self,ordinal,qty):
        return qty if '--partial' not in sys.argv else super().executed_quantity(ordinal,qty)
    def exit_symbol(self,ordinal):
        return 'ETHUSDT' if '--secondary' in sys.argv or '--dynamic' in sys.argv and '--ticket-cap' in sys.argv else 'BTCUSDT'
    def inventory(self):
        sales=0
        cash=Decimal(10000)
        axes={s:[Decimal(0),Decimal(0)] for s in self.symbols}
        for row,fills in self.orders.values():
            sym=row['symbol']
            for f in fills:
                qty=Decimal(f['qty'])
                price=Decimal(f['price'])
                cash-=Decimal(f['commission'])
                size,basis=axes[sym]
                if row['side']=='BUY':
                    assert size==0
                    axes[sym]=[qty,price]
                else:
                    sales+=1
                    assert row['reduceOnly'] and sym==self.exit_symbol(sales) and qty<=size
                    cash+=qty*(price-basis)
                    axes[sym][0]-=qty
        return cash,axes
    def snapshot(self):
        cash,axes=self.inventory()
        return cash,sum(q*b/5 for q,b in axes.values()),[
            dict(symbol=s,positionSide='BOTH',positionAmt=str(q),markPrice='100')
            for s,(q,b) in axes.items() if q]
    def axes(self):
        return [dict(instrument=s,position_side='BOTH',qty=str(q),margin=format(q*b/5,'f'))
            for s,(q,b) in self.inventory()[1].items()]
    def holdings(self):
        return [dict(asset=k,free=str(v),locked='0') for k,v in [('BTC',0),('ETH',0),('USDT',self.snapshot()[0])]]
    def route(self,method,path,params):
        cash,margin,positions=self.snapshot()
        if method=='GET':
            if path=='/fapi/v3/account':
                return 200,dict(assets=[dict(asset='USDT',walletBalance=str(cash),positionInitialMargin=str(margin),openOrderInitialMargin='0')])
            if path=='/fapi/v3/positionRisk':return 200,positions
            if path=='/sapi/v1/portfolio/account':return 400,dict(code=-21001)
            if path=='/fapi/v1/feeBurn':return 200,dict(feeBurn=False)
            if path=='/fapi/v1/symbolConfig':
                return 200,[dict(symbol=params['symbol'],marginType='CROSSED',isAutoAddMargin=False,leverage=5)]
            if path=='/fapi/v3/balance':
                return 200,[dict(asset='USDT',accountAlias='CtrlMargin',balance=str(cash),availableBalance=str(cash-margin),crossWalletBalance=str(cash),crossUnPnl='0')]
            if path in ['/fapi/v1/openOrders','/fapi/v1/openAlgoOrders','/fapi/v1/income']:return 200,[]
        return super().route(method,path,params)

def exercise(args,root,*,funding=None):
    retire=Retirement('full')
    retire.peer=Wallet if funding is None else funding.wallet

    def fixture_projection(lane, service, **kwargs):
        # inspect-live accepts LIVE only. Supply the isolated static grant the
        # same way as the Spot owner probe. Keep the normal component checks.
        assert lane == root/'PERP-graph' and service == read(lane/'service.json')
        assert service['mode'] == 'LIVE_CONTROLLED' and service['domain']['product'] == 'PERP'
        assert service['venue']['adapter'] == 'BINANCE_NATIVE_LOOPBACK'
        assert service['venue']['addr'].startswith('127.0.0.1:')
        grant, = service['execution_authorizations']
        assert grant['strategy_id'] == 's' and grant['authorization_ref'].startswith('operator-')
        assert 'single_execution' not in grant
        return cli['review_components'](service, dict(funding_source=None, strategy_grants=[grant],
            manual_operator=grant['authorization_ref'], required_components=['journal','service','reader','worker']))

    with patch.dict(cli['native'].__globals__,inspect_components=fixture_projection), \
            supervised(args,root,'PERP','graph',retirement=retire) as (out,peer,p,result,count,control,env):
        print(result['status'],flush=True)
        assert p.poll() is None and result['status']=='SERVICE_AUTHORIZED'
        svc=read(out/'service.json')
        assert svc['mode']=='LIVE_CONTROLLED' and peer.address.startswith('127.0.0.1:')
        with patch.dict(os.environ,env),patch.dict(cli['native'].__globals__,binary=lambda n:args.bin_dir/(n+EXE)):
            scope=dict(venue='binance',instrument='ETHUSDT',product='PERP')
            w=read(out/'worker.json')
            expiry=(datetime.now(timezone.utc)+timedelta(minutes=10)).isoformat(timespec='seconds')
            intent=dict(kind='CONTINUOUS',capital='2000',expires_at=expiry,account_liability='FULL_USD_M_WALLET')
            rules=retire.rules('PERP')[:1]
            rules[0]['when']['items'][0]['right']=demo.constant(110)
            rules[0]['when']['items'].append(cli['compare'](dict(kind='POSITION'),'EQ','0'))
            secondary='--secondary' in sys.argv
            if secondary:
                rules+=retire.rules('PERP')[1:]
                intent.update(wind_down=dict(interval_ms=150,max_attempts=3,timeout_ms=45000))
            plan=cli['compose']('extra',scope,dict(w['source_bindings'][0],instrument='ETHUSDT'),rules)
            req=cli['native']('myrmeon-replay','--research',request=dict(plan,action='compose'))['request']
            params=out,svc,intent,req,cli['authorization_expiry_ns'](expiry),sha256(b'other').hexdigest()
            try:
                preview=cli['personal_book'](*params)
                print(cli['personal_book'](*params,submit=preview)['status'],flush=True)
                wait_for(lambda:len(peer.orders),lambda n:n==2,seconds=12)
                time.sleep(2)
                rows=control('history-live',str(out),'orders','0','25',preview['contract'])['data']
                assert len(rows)==1 and rows[0]['instrument']=='ETHUSDT' and rows[0]['filled_qty']=='1',rows
                assert {r['symbol'] for r,_ in peer.orders.values()}=={'BTCUSDT','ETHUSDT'}
                assert len(peer.submitted)==2
                print('PASS',peer.snapshot(),flush=True)
                if funding is not None:
                    funding.verify(out, svc, peer, p, control, preview["contract"] if args.shared_exit else None)
                    return
                if args.shared_exit:
                    def call(data):
                        save(out/'probe.json',data)
                        return control('--config',str(out/'control.json'),'--action','operator-contract',
                            '--request',str(out/'probe.json'),'--command-id',secrets.token_hex(16))
                    contract=preview['contract'] if secondary else svc['execution_risk']['manual_operator']
                    def view():
                        return call(dict(contract=contract,operation='STATUS'))
                    initial=view()
                    assert initial['exit_supported']
                    call(dict(operation='CLOSE_AND_STOP',contract=contract,revision=initial['revision']))
                    if '--partial' in sys.argv:
                        status=wait_for(view,lambda v:v['attempts']==2 and v['orders_state']=='CLEAR',seconds=27)
                        assert not status['retirement_verified'] and status['position_count']==1
                        assert peer.inventory()[1]['BTCUSDT'][0]==Decimal('0.5') and peer.inventory()[1]['ETHUSDT'][0]==1
                        print('PASS residual exposure after partial and rejection')
                        return
                    wait_for(view,lambda v:v['stopped'] and v['retirement_verified'],seconds=27)
                    assert peer.inventory()[1]['BTCUSDT'][0]==int(secondary) and peer.inventory()[1]['ETHUSDT'][0]==int(not secondary)
                    assert len(peer.submitted)==3
                    print('PASS dedicated reduce-only exit',peer.snapshot(),flush=True)
                stop_test_supervisor(p)
                witness(out,svc,peer)
                restarted=[]
                orig=subprocess.Popen
                def spawn(cmd,*a,**kw):
                    child=orig(cmd,*a,**kw)
                    if Path(cmd[0]).stem=='myrmeon-supervisor': restarted.append(child)
                    return child
                try:
                    with patch.object(subprocess,'Popen',spawn):
                        cli['resume_owner'](out)
                    ready=read(out/'service-ready.json')
                    assert ready['restore_epoch']==2 and ready['reconciled_in_memory'] and ready['stopped']
                    assert len(peer.submitted)==2+int(args.shared_exit)
                    print('PASS recovery no resend')
                finally:
                    for child in restarted:stop_test_supervisor(child)
                    if (out/'service-status.recovery.json').exists():
                        print(str(read(out/'service-status.recovery.json'))[:500])
            finally:
                print('orders',peer.snapshot(),flush=True)
                st=read(out/'service-status.json')
                print({k:v for k,v in st.items() if 'reason' in k or 'fault' in k or 'reject' in k or 'funding' in k})
                for f in ('worker.log','service.log','service-status.install-errors.log'):
                    if (out/f).exists():print((out/f).read_text()[-250:])

if __name__=='__main__':
    args=SimpleNamespace(bin_dir=Path(sys.argv[1]).resolve(),pg_bin=Path(sys.argv[2]),pool_fixture=True,shared_exit='--exit' in sys.argv,second_spot=True)
    with tempfile.TemporaryDirectory() as folder:
        with database(Path(folder),args.pg_bin):
            exercise(args,Path(folder))
