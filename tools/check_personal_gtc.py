"""Local TLS peer only. Verify personal GTC wire type, delivery and accounting."""
import sys,time,tempfile,uuid,argparse
from pathlib import Path
from check_supervised_execution import supervised, database, read, save
from check_supervised_retirement import ObservedPeer, Retirement
from unittest.mock import patch

def exercise(root, product, args):
    class Fixture(ObservedPeer):
        def route(self,method,path,params):
            if path=="/api/v3/account/commission":
                return 200,dict(symbol=params["symbol"],discount=dict(enabledForAccount=False,enabledForSymbol=False))
            return super().route(method,path,params)
    retirement=Retirement("flat")
    from check_owner_perp import Wallet
    class Perp(Wallet):
        symbols=("BTCUSDT",)
    retirement.peer=Fixture if product=="SPOT" else Perp
    with supervised(args,root,product,"graph",retirement=retirement) as (out,peer,p,_,_,control,env):
        conf=read(out/"service.json")
        key="personal-gtc"
        def op(action,**fields):
            save(out/"query.json",dict(operation=action,request_id=key,**fields))
            return control("--config",str(out/"control.json"),"--action","personal-order",
                "--command-id",uuid.uuid4().hex,"--request",str(out/"query.json"))
        from check_supervised_execution import cli
        intent=dict(execution_id=key,execution=dict(base=conf["base"],quote=conf["quote"]),
            fee_upper_bps=conf["fee_bps"],max_order="50",order=dict(side="BUY",order_type="LIMIT",
            time_in_force="GTC",quantity="0.1",price="101"))
        terms=cli["personal_terms"](intent,conf["domain"],time.time_ns()+30_000_000_000,1)
        review=op("PREVIEW",terms=terms)
        assert "review_sha256" in review,review
        op("SUBMIT",terms=terms,review_sha256=review["review_sha256"])
        for _ in range(150):
            result=op("STATUS")
            if result["state"] in ("FILLED","REJECTED","PROVEN_NOT_SENT"):break
            time.sleep(.1)
        assert result["state"]=="FILLED" and len(peer.orders)==1 and not result["funds_reserved"],result
        assert result["orders"][0]["filled"]=="0.1"
        print("PASS",product,"GTC",result["state"])

if __name__=="__main__":
    args=argparse.Namespace(bin_dir=Path(sys.argv[1]).resolve(),personal=True,pool_fixture=True,second_spot=False,resting=True,defer_reader=True)
    with tempfile.TemporaryDirectory() as folder:
        root=Path(folder)
        with database(root,Path(sys.argv[2])):
            for product in ("SPOT","PERP"):
                exercise(root,product,args)
