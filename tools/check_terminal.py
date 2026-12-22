"""Native manual orders through the Gateway and an isolated TLS peer. No Worker."""
from check_owner_reuse import *
from check_owner_perp import Wallet

class TerminalPeer(Peer):
    def executed_quantity(self,ordinal,qty):
        return qty

    def route(self,method,path,params):
        if method=="POST" and path in ("/api/v3/order","/fapi/v1/order") and params["type"]=="MARKET":
            assert "price" not in params and "timeInForce" not in params
            if self.product=="SPOT" and params["side"]=="BUY":
                assert Decimal(params["quoteNotionalLimit"])==(11 if "--ticket-cap" in sys.argv else 100)
            code, reply=super().route(method,path,dict(params,type="LIMIT",price="100",timeInForce="IOC"))
            row,_=self.orders[params["newClientOrderId"]]
            row.update(price="0",type="MARKET",timeInForce="GTC")
            if "quoteNotionalLimit" in params:
                row["quoteNotionalLimit"]=params["quoteNotionalLimit"]
            if code==200:
                reply.update(row)
            return code,reply
        return super().route(method,path,params)

class PerpPeer(TerminalPeer,Wallet):
    def inventory(self):
        if '--short' not in sys.argv:
            return super().inventory()
        cash=Decimal(10000)
        axes={s:[Decimal(0),Decimal(100)] for s in self.symbols}
        for row, fills in self.orders.values():
            qty=axes[row["symbol"]][0]
            for fill in fills:
                size=Decimal(fill["qty"])
                if row["side"]=="SELL":
                    assert not row["reduceOnly"] and qty==0
                    qty-=size
                else:
                    assert row["reduceOnly"] and size<=-qty
                    qty+=size
                cash-=Decimal(fill["commission"])
            axes[row["symbol"]][0]=qty
        return cash,axes

    def snapshot(self):
        cash,margin,positions=super().snapshot()
        return cash,abs(margin),positions

    symbols=("BTCUSDT",)
    def route(self,method,path,params):
        if method=="GET":
            return Wallet.route(self,method,path,params)
        return super().route(method,path,params)

def verify(args,root):
    args.personal=True
    retire=Retirement("full")
    perp="--perp" in sys.argv
    product="PERP" if perp else "SPOT"
    retire.peer=PerpPeer if perp else TerminalPeer
    with supervised(args,root,product,"graph",retirement=retire) as (out,peer,proc,started,_,control,env):
        assert started["status"]=="SERVICE_AUTHORIZED" and not peer.submitted,started
        svc=read(out/"service.json")
        assert svc["mode"]=="LIVE_CONTROLLED" and peer.address.startswith("127.0.0.1:")
        assert not (out/"worker.json").exists() and not svc["execution_authorizations"]
        assert svc["execution_risk"]["manual_operator"] == "private-operator"
        scope={k:svc["domain"][k] for k in ("instrument","venue","product")}
        expiry=(datetime.now(timezone.utc)+timedelta(minutes=10)).isoformat(timespec="seconds")
        with patch.dict(os.environ,env),patch.dict(cli["native"].__globals__,binary=lambda n:args.bin_dir/(n+EXE)):
            op=cli["personal_control"]
            resting=[]
            sides=("SELL","BUY") if "--short" in sys.argv else ("BUY","SELL")
            for i,side in enumerate(sides if perp or "--personal" in sys.argv else ("BUY","SELL","BUY","BUY")):
                order=dict(side=side,order_type="MARKET",quantity="0.1")
                if i>=2:
                    order.update(order_type="LIMIT",time_in_force="GTC",price="95")
                intent=dict(kind="SINGLE_EXECUTION",order=order,capital="1000",max_order="100",fee_upper_bps=10,
                    max_position_notional="1000",execution=dict(scope,base=scope["instrument"][:-4],quote="USDT"),expires_at=expiry,execution_id="first" if i==0 else "terminal-"+str(i))
                if "--ticket-cap" in sys.argv:
                    intent["max_order"]="11" if not i else "16"
                if "--reject-cap" in sys.argv:
                    intent["max_order"]="1"
                if perp:
                    intent["execution"].update(initial_margin_bps=2000,maintenance_margin_bps=500)
                    if i:order["reduce_only"]=True
                key=intent["execution_id"]
                terms=cli["personal_terms"](intent,svc["domain"],time.time_ns()+30000000000,1)
                def preview():
                    return op(out,"PREVIEW",key,terms=terms)
                review=wait_for(preview,lambda r:r["allowed"] or r.get("reason")=="RISK_LIMIT")
                if "--reject-cap" in sys.argv:
                    assert not review["allowed"] and not peer.submitted,review
                    print("PASS ticket ceiling blocked before venue")
                    return
                assert review["allowed"],review
                for _ in range(2):
                    op(out,"SUBMIT",key,terms=terms,review_sha256=review["review_sha256"])
                state=wait_for(lambda:op(out,"STATUS",key),
                               lambda x: x.get("state")=="FILLED" if i<2 else "CANCEL" in x.get("actions", ()))
                assert state["funds_reserved"]==(i>=2) and len(peer.orders)==len(peer.submitted)==i+1,state
                assert all(row["symbol"]==scope["instrument"] for row,_ in peer.orders.values())
                if i>=2:
                    row,=state["orders"]
                    resting.append((key,row))
            if resting:
                (first,held),(second,other)=resting
                cancel=dict(order=held["id"],order_revision=held["revision"])
                try:
                    op(out,"CANCEL",second,**cancel)
                except ValueError:
                    pass
                else:
                    raise AssertionError("cross-ticket cancellation accepted")
                assert not peer.cancelled.is_set()
                op(out,"CANCEL",first,**cancel)
                assert peer.cancelled.wait(5)
                final=wait_for(lambda:op(out,"STATUS",first),lambda x:x["state"] in ("CANCELED","CANCELLED"))
                assert not final["funds_reserved"] and final["order_id"]==held["id"]
                active=op(out,"STATUS",second)
                assert active["order_id"]==other["id"] and active["funds_reserved"] and "CANCEL" in active["actions"]
                print("PASS GTC cross-request rejection, cancellation and independent hold")
            if perp:
                assert peer.snapshot()==(Decimal("9999.99999998"),Decimal(0),[])
                print("PASS USD-M",sides[0],"and reduce-only",sides[1])
                return
            assert peer.balances()[:2]==(Decimal(0),Decimal("9999.99999998"))
            print("PASS Spot buy, sell, cash and inventory")

if __name__=="__main__":
    args=SimpleNamespace(bin_dir=Path(sys.argv[1]).resolve(),pg_bin=Path(sys.argv[2]),pool_fixture=True,second_spot=False)
    with tempfile.TemporaryDirectory() as folder:
        with database(Path(folder),args.pg_bin):
            verify(args,Path(folder))
