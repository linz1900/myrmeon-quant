"""Synthetic desktop and CLI checks. No personal profile or network."""
import json,sys,tempfile,shutil
from pathlib import Path
here=Path(__file__).resolve().parent
src=here.parent
sys.path[:0]=[str(src/p) for p in ('mcp','desktop/bridge','release/runtime')]
import Myrmeon as c,operator_live as bridge
calls=[]
preview=dict(verdict='READY',allowed=True)
account=dict(venue="polymarket",product="PREDICTION_CLAIM",account_id="mock",revision=1,live_enabled=False,verification="LIVE_ACCOUNT_READ_VERIFIED",environment="LIVE",state="CONFIGURED")
row=dict(request="WAITING",actions=["WITHDRAW"],write="NOT_STARTED",liability="NONE")
def native(name,*a,**kw):
    if name=='myrmeon-reader':
        return [dict(mapping="RESOLVED",outcomes=[dict(asset_id="512",name="Yes",instrument="fixture-yes")])]
    assert name=='myrmeon-control',name
    if a[:2]==('credentials','status'): return dict(accounts=[account])
    if a[0]=='validate-lane': return dict(scope='fixture',reader_bindings=[],market_sources=[])
    if a[:2]==('credentials','inspect-live'):
        svc=c.document(Path(kw["request"]["service_config"]))
        return dict(strategy_grants=[], manual_operator="private-operator", funding_source="desk-tickets",
                    required_components=["journal","reader","service"], lane_sha256=c._desk_digest(svc))
    if a[:2]==('credentials','authorize-live'):
        svc=c.document(Path(kw["request"]["service_config"]))
        assert svc["execution_authorizations"]==[] and "capital_management" not in svc
        assert svc["limits"]["price_band_bps"] is None
        assert svc["account_policy"]["sources"]["price_band_bps"]=="DEFAULT"
        assert svc["execution_risk"]["manual_operator"]=="private-operator"
        assert "personal-order-v1" not in json.dumps(svc)
        lane=Path(svc["ready_file"]).parent
        assert "worker" not in c.document(lane/"supervisor.json")["components"]
        account.update(live_enabled=True,service_config=str(lane/"service.json"),registered_revision=1,
                       registered_risk_domain=svc["domain"]["risk_domain"],registered_lane_sha256=c._desk_digest(svc),
                       approved_lane_sha256=c._desk_digest(svc))
        return dict(approved_lane_sha256=c._desk_digest(svc))
    if a[-1]=="status": return dict(auth_generation=1,economic_restore_complete=True,
                                    send_control="AUTHORIZED",stopped=False,gateway_stopped=False)
    assert a[3]=="personal-order"
    data=c.document(Path(a[-1]))
    op=data["operation"]
    calls.append(op)
    assert data["request_id"]=="synthetic-single-example"
    if op in ("PREVIEW","SUBMIT"):
        assert data["terms"]["account_scope"]=="mock"
        assert data["terms"]["order"]["quantity"]=="10"
    if op=="PREVIEW":
        return dict(status="OK",request_id=data["request_id"],review_sha256="f"*64,
                    **preview)
    if op=="SUBMIT":
        assert data["review_sha256"]=="f"*64
        if "--pending" in sys.argv:
            return dict(status="OK",phase="REQUEST",state="AWAITING_JOURNAL",request_id=data["request_id"])
    if op=="WITHDRAW": row.update(request="WITHDRAWN",actions=[],write="PROVEN_NOT_SENT")
    if op=="CANCEL":
        assert data["order"]=="a"*64 and data["order_revision"]=="b"*64
        row["orders"][0].update(cancel_state="PENDING",cancelable=False)
    return dict(row,status="OK",request_id=data["request_id"],review_sha256="f"*64)
c.native=native
c.initial_collateral=lambda a:"100"
c.binary=lambda name:name
c.ports=lambda n:["127.0.0.1:12345"]*n
c.private_pg=lambda path:{}
c.launch_reviewed=lambda lane,res,grant:dict(res,status="SERVICE_AUTHORIZED")
with tempfile.TemporaryDirectory() as tmp:
    home=Path(tmp).resolve()
    c.PROGRAM=home/'fixture'
    shutil.copytree(src/'release/templates',c.PROGRAM/'config')
    config=home/'config'
    config.mkdir()
    op=bridge.PersonalOperator(config,c.PROGRAM)
    op.cli=lambda:c
    d=c.document(src/'examples/manual-live/polymarket-single.synthetic.json')
    d["single_execution"]["order"]=dict(order_type="GTC",side="BUY",price="0.50",quantity="10")
    def wallet_for(cap, settings):
        intent = dict(kind="SINGLE_EXECUTION", market=d["execution"]["market"], asset_id="512", outcome="Yes",
                      tick_size="0.01", fee_upper_bps=100, order=d["single_execution"]["order"],
                      max_order=cap, capital=cap, ticket_settings=settings)
        spec, _ = c.connection_plan(intent, account, 1)
        svc = spec["service"]
        c.personal_wallet(svc, intent=intent)
        return svc
    spot_market = dict(venue="binance", product="SPOT", base="ETH", quote="USDT", instrument="ETHUSDT")
    spot_domain = dict(spot_market, account="mock")
    spot_buy = dict(kind="SINGLE_EXECUTION", execution_id="spot-quantity", execution=spot_market,
                    capital=c.PERSONAL_UNBOUNDED, max_order="50", max_position_notional="500",
                    fee_upper_bps=10, order=dict(side="BUY", order_type="MARKET", quantity="0.02"))
    for cap in (None, "0", c.PERSONAL_UNBOUNDED, "50.000000001"):
        try:
            c.personal_terms(dict(spot_buy, max_order=cap), spot_domain, 10, 1)
        except ValueError as exc:
            assert "payment cap" in str(exc)
        else:
            raise AssertionError("missing payment cap accepted")
    terms = c.personal_terms(spot_buy, spot_domain, 10, 1)
    assert terms["order"]["quantity"] == "0.02" and terms["order"]["max_order"] == "50"
    assert terms["order"]["quantity_kind"] == "BASE"
    assert terms["schema"] == "myrmeon-order-request/2" and terms["wait_policy"] == "NO_WAIT"
    try: c.personal_terms(dict(spot_buy, wait_policy="UNTIL_DEADLINE"), spot_domain, 10, 1)
    except ValueError: pass
    else: assert False, "Immediate orders cannot opt in"
    print("PASS spot quantity and payment cap independent of wallet defaults")
    small = wallet_for("6", {})
    large = wallet_for("50", {})
    assert small["limits"] == large["limits"] and small["limits"]["max_open_orders"] == c.PERSONAL_OPEN_UNBOUNDED
    assert small["allocations"] == large["allocations"]
    assert c.decimal_cash(small["allocations"][0]["amount"]) == 100
    single = wallet_for("6", {"max_open_orders": 1})
    assert single["account_policy"]["sources"]["max_open_orders"] == "EXPLICIT"
    assert single["limits"]["max_open_orders"] == 1
    assert wallet_for("50", {"max_open_orders":1})["limits"]["max_open_orders"] == 1
    print("PASS personal wallet independent of first ticket, explicit single slot retained")
    def review(): return op.review(d,"mock","zh")
    r=review()
    assert r["account_only"] and not calls
    assert op.confirm(r["id"],r["review_sha256"])["status"]=="PERSONAL_ACCOUNT_ENABLED" and not calls
    for verdict in ("WAITABLE", "BLOCKED", "UNKNOWN", None):
        preview.update(verdict=verdict,allowed=False,reason="ACCOUNT_RESOURCE_STALE")
        try: review()
        except ValueError as exc: assert "ACCOUNT_RESOURCE_STALE" in str(exc)
        else: assert False, "Unready request advanced to confirmation"
    d["single_execution"]["wait_policy"]="UNTIL_DEADLINE"
    preview.update(verdict="WAITABLE")
    waiting=review()
    assert "允许等待" in waiting["summary"] and "WAITABLE" in waiting["summary"]
    preview.update(verdict="BLOCKED",reason="ACCOUNT_CONFLICT")
    try: review()
    except ValueError as exc: assert "ACCOUNT_CONFLICT" in str(exc)
    else: assert False, "A hard denial cannot queue"
    del d["single_execution"]["wait_policy"]
    assert calls==["PREVIEW"]*6
    preview.clear()
    preview.update(verdict="READY",allowed=True)
    r=review()
    assert "不排队" in r["summary"]
    ident=r["id"]
    assert op.confirm(ident,r["review_sha256"])["status"]==("AWAITING_JOURNAL" if "--pending" in sys.argv else "PERSONAL_ORDER_RECEIVED")
    try: op.confirm(ident,r["review_sha256"])
    except ValueError as e: assert 'Already submitted' in str(e)
    else: assert False
    assert calls.count("SUBMIT")==1
    def status(): return op.manage(dict(id=ident,operation="STATUS"))
    st=status()
    assert st["personal"]["withdraw"]
    print("M1 PASS no worker, activation-only, preview, waiting, double-click guard")
    r=op.manage(dict(id=ident,operation="WITHDRAW",revision=st["revision"]))
    assert r["personal"]["request"]=="WITHDRAWN"
    for state in ("EXPIRED","REJECTED"):
        row.update(request=state)
        assert status()["personal"]["request"]==state
    print("M2 PASS withdrawal, expiry and rejection display")
    row.update(request="ADMITTED",write="POSSIBLY_SENT",liability="RESERVED")
    assert status()["personal"]["liability"]=="RESERVED"
    row.update(order="PARTIALLY_FILLED",write="CONFIRMED",actions=["CANCEL"],orders=[dict(id="a"*64,revision="b"*64,cancelable=True)])
    st=status()
    r=op.manage(dict(id=ident,operation="CANCEL",revision=st["revision"],order="a"*64,order_revision="b"*64))
    assert r["orders"][0]["cancel_state"]=="PENDING"
    row.update(liability="FEE_PENDING")
    assert status()["personal"]["liability"]=="FEE_PENDING" and calls.count("SUBMIT")==1
    print("M3 PASS unknown, partial, original-order cancellation, fee pending")
    for product in ("SPOT","PERP"):
        market=dict(venue="binance",product=product,base="ETH",quote="USDT",instrument="ETHUSDT")
        if product=="PERP": market.update(initial_margin_bps=1000,maintenance_margin_bps=500)
        i=dict(kind="SINGLE_EXECUTION",execution_id="mock",execution=market,capital="100",max_order="50",
               max_position_notional="100",fee_upper_bps=20,order=dict(side="BUY",order_type="LIMIT",quantity="0.02",price="2000",time_in_force="GTC"))
        spec,_=c.connection_plan(i,dict(account,venue="binance",product=product),1,reuse=True)
        assert c.personal_terms(i,spec["service"]["domain"],1,1)["order"]["quantity_kind"]=="BASE"
        print("M1 PASS "+product+" normalized no compiler")

    import importlib.util,argparse
    from unittest.mock import patch
    (c.PROGRAM/"desktop/bridge").mkdir(parents=True)
    shutil.copyfile(src/"desktop/bridge/operator_live.py",c.PROGRAM/"desktop/bridge/operator_live.py")
    c.write(home/"input.json",d)
    args=argparse.Namespace(input=home/"input.json",config_root=config,confirm=None,window=False,start=True,language="zh",account="mock",pg_config=None)
    def factory(spec):
        import types
        m=types.ModuleType(spec.name)
        class Loader:
            def exec_module(self,module): module.PersonalOperator=lambda *_:op;module.IDENTITY=bridge.IDENTITY
        spec.loader=Loader()
        return m
    with patch.object(importlib.util,"module_from_spec",factory):
        r=c.connect_live(args)
        assert r["status"]=="REVIEW_REQUIRED"
        assert c.connect_live(args)["id"]==r["id"]
        args.confirm="0"*64
        try: c.connect_live(args)
        except FileNotFoundError: pass
        else: assert False
        assert calls.count("SUBMIT")==1
        print("M1 PASS CLI preview reuses receipt, unknown digest blocked")
    lane=Path(account["service_config"]).parent
    c.write(lane/"supervisor-report.json",dict(pid=123,launch_id="fixture",state="READY",components={k:dict(status="READY") for k in ["service","journal","reader"]}))
    assert c.supervisor_phase(lane,123,expected={"journal","reader","service"})=="READY"
    c.resume_owner(lane)
    assert calls.count("SUBMIT")==1
    print("M3 PASS original service reattach, no resubmit")

    # Reusing a request ID with different terms must fail before SUBMIT.
    # Older conflicting receipts must never inherit the winning request.
    d["single_execution"]["order"]["price"]="0.49"
    def collision(name,*args,**kw):
        if name=="myrmeon-control" and args[3:4]==("personal-order",):
            data=c.document(Path(args[-1]))
            if data["operation"]=="PREVIEW":
                return dict(status="OK",request_id=data["request_id"],review_sha256="d"*64,**preview)
            if data["operation"]=="SUBMIT":
                raise AssertionError("Duplicate reached SUBMIT")
        return native(name,*args,**kw)
    with patch.object(c,"native",collision):
        lost=review()
        try: op.confirm(lost["id"],lost["review_sha256"])
        except ValueError as exc: assert "DuplicateConflict" in str(exc)
        else: raise AssertionError("Accepted a conflicting request")
    # Recreate the losing marker written by older versions before native refusal.
    marker = op.root/"manual-contracts"/(lost["id"]+".submitted.json")
    assert not marker.exists()
    c.write(marker, dict(state="SUBMISSION_PENDING", review_sha256=lost["review_sha256"]))
    row.update(request="WAITING",actions=["WITHDRAW"],orders=[])
    for action in ("STATUS","WITHDRAW","CANCEL"):
        params=dict(id=lost["id"],operation=action)
        if action=="CANCEL":
            row.update(request="ADMITTED",actions=["CANCEL"],
                       orders=[dict(id="a"*64,revision="b"*64,cancelable=True)])
            params.update(order="a"*64,order_revision="b"*64)
        if action!="STATUS":
            params["revision"]=status()["revision"]
        count=len(calls)
        try: op.manage(params)
        except ValueError as exc: assert "receipt does not match" in str(exc)
        else: raise AssertionError("Conflicting receipt controls a different order")
        assert calls[count:]==["STATUS"]
    assert status()["orders"][0]["cancelable"]
    print("PASS conflicting attempt cannot observe, withdraw or cancel the winning request")
