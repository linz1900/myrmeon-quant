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
    if a[:2]==('credentials','inspect-live'): return dict(strategy_grants=[], manual_operator="personal-order-v1", funding_source="desk-tickets", required_components=["journal","reader","service"], lane_sha256="c"*64)
    if a[:2]==('credentials','authorize-live'):
        svc=c.document(Path(kw["request"]["service_config"]))
        assert svc["execution_authorizations"]==[] and "capital_management" not in svc
        assert svc["limits"]["price_band_bps"] is None
        assert svc["account_policy"]["sources"]["price_band_bps"]=="DEFAULT"
        assert svc["execution_risk"]["manual_operator"]=="personal-order-v1"
        lane=Path(svc["ready_file"]).parent
        assert "worker" not in c.document(lane/"supervisor.json")["components"]
        account.update(live_enabled=True,service_config=str(lane/"service.json"))
        return dict(approved_lane_sha256="c"*64)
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
    def wallet_for(cap, settings, prior=None):
        intent = dict(kind="SINGLE_EXECUTION", market=d["execution"]["market"], asset_id="512", outcome="Yes",
                      tick_size="0.01", fee_upper_bps=100, order=d["single_execution"]["order"],
                      max_order=cap, capital=cap, ticket_settings=settings)
        spec, _ = c.connection_plan(intent, account, 1, personal=True)
        svc = spec["service"]
        c.personal_wallet(svc, prior, intent=intent)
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
    assert wallet_for("50", {}, single)["limits"]["max_open_orders"] == 1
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
        spec,_=c.connection_plan(i,dict(account,venue="binance",product=product),1,reuse=True,personal=True)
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

    from types import SimpleNamespace
    service=c.document(lane/"service.json")
    service["execution_risk"]["manual_operator"]="legacy"
    (lane/"service.json").write_text(json.dumps(service))
    with patch.object(c,'desktop_binding',return_value=(lane,None)),patch.object(c,'additional_contract',return_value="original") as old:
        for registered in (account,dict(account,service_config=None)):
            assert c.personal_connect(SimpleNamespace(start=True),lane.parent.parent.parent,lane,{},registered,1)=="original"
        assert old.call_count==2
    # A legacy marker alone is not evidence of an approved static grant.
    with patch.object(c, "desktop_binding", return_value=(lane, None)):
        try:
            c.personal_connect(SimpleNamespace(start=True), lane.parents[2], lane, {}, account, 1)
        except ValueError as exc:
            assert "Original account identity" in str(exc)
        else:
            raise AssertionError("unapproved legacy owner accepted")
    print('PASS preserve existing legacy owner with and without registered path')

from copy import deepcopy
for product in ("SPOT","PERP","PREDICTION_CLAIM"):
    old=dict(domain=dict(product=product),capital=dict(cap="77"),limits=dict(
        price_band_bps=350,max_order_notional="29",max_in_flight_notional="41",max_open_orders=12),
        execution_risk=dict(manual_operator="personal-order-v1"))
    for initial,expected,source in [(None,350,"UNKNOWN"),({},None,"DEFAULT"),
                                     (dict(ticket_settings=dict(price_band_bps=350)),350,"EXPLICIT")]:
        new=deepcopy(old)
        new.update(allocations=[dict(strategy="desk-tickets",asset="quote")],balances=dict(quote="120"))
        c.personal_wallet(new,old,original=initial)
        assert new["limits"]==dict(old["limits"],price_band_bps=expected)
        assert new["account_policy"]["sources"]["price_band_bps"]==source
        assert new["account_policy"]["sources"]["max_open_orders"] == "UNKNOWN"
        assert new["capital"]["cap"]=="77" and new["allocations"][0]["amount"]=="77"
print("PASS three products, explicit/default/unknown, independent amount caps")
