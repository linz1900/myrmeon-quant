"""Offline component test using installed Chrome, Playwright, Node and desktop dependencies.

All IPC ends in the synthetic invoke handler. No app profile, local API or Tauri process.
"""
from pathlib import Path
import subprocess
import sys

from playwright.sync_api import sync_playwright, expect

DESKTOP = Path(__file__).resolve().parents[1] / "desktop"
BUILD = """
const esbuild = require('node:module').createRequire(require.resolve('vite'))('esbuild');
const bundle = esbuild.buildSync({
  stdin: { contents: require('fs').readFileSync(0,'utf8'), loader:'tsx', resolveDir:process.cwd() },
  loader:{'.png':'empty','.svg':'empty','.css':'empty'}, write:false, bundle:true, jsx:'automatic', define:{'process.env.NODE_ENV':'"production"'}
});
process.stdout.write(bundle.outputFiles[0].contents);
"""
ENTRY = """
import {createRoot} from 'react-dom/client';
import {QueryClient, QueryClientProvider} from '@tanstack/react-query';
import {AccountActivity} from './src/pages/lane/OrderActivity';
import {ContractManagement} from './src/pages/lane/ContractManagement';
import {SettingsPage} from './src/pages/Settings';
import {ManualLive} from './src/pages/lane/ManualLive';
import {selectPersonalAccount} from './src/personalAccounts';

const client=new QueryClient();
const unlimited="999999999999999999.99999999";
const accounts=["ETH","BTC"].map((base,i)=>({
  account_id:base, alias:base, venue:"binance", product:"SPOT", environment:"LIVE",
  credential_revision:1, service_status:"available", allowed_actions:[],
  ticket_defaults:{venue:"binance",product:"SPOT",base,quote:"USDT",instrument:base+"USDT",
    capital:unlimited,max_order:unlimited,max_position_notional:"500",fee_upper_bps:10,
    claims:[],sources:{max_position_notional:"EXPLICIT"}}
}));
window.accountsForTest=()=>accounts[0].ticket_defaults;
window.requests=[];
window.choose=selectPersonalAccount;
window.contractOrder={id:"contract-order",instrument:"ETHUSDT",side:"BUY",price:"100",
  filled:"0.2",quantity:"1",revision:"order-v1",state:"PARTIALLY_FILLED",cancel_state:"CANCEL_POSSIBLY_SENT",
  cancelable:true,liability:"PARTIAL_AND_RESERVED",reserved_cash:"80.08",reserved_qty:"0",reserved_fee:"0.02",released:"0"};
window.rebind=patch=>{
  Object.assign(accounts[0],patch);
  client.setQueryData(["personal-accounts"],{accounts:structuredClone(accounts)});
};
window.__TAURI_INTERNALS__={invoke:async (name,args)=>{
  if(name==="manual_strategy_import") return {imported:true,digest:args.digest};
  if(name==="manual_live_contract" && args.request==null) return [];
  if(name==="manual_live_contract" && args.request?.operation==="PUBLIC_TICKET_MARKET"){
    const {market_id,asset_id}=args.request;
    const market={id:market_id,outcomes:["Yes","No"],positionIds:["512","513"]};
    return asset_id?{market,asset_id,fee_bps:"21",tick_size:"0.001",bids:"0.38",asks:"0.41"}:{market};
  }
  if(name==="manual_live_contract" && args.request?.operation==="HISTORY"){
    window.historyRequest=args.request;
    return {id:args.request.id,data:[],next_offset:null};
  }
  if(name==="manual_live_contract" && args.request?.operation==="STATUS"){
    if(args.request.id==="import-review"){
      window.receiptReads=(window.receiptReads??0)+1;
      return {id:"import-review",account:"ETH",personal:{request_id:"imported-on-eth",state:"REJECTED",
        reason:"GATEWAY_DISCONNECTED",write:"PROVEN_NOT_SENT"}};
    }
    return {id:"contract",account:"ETH",strategy:"fixture",revision:"v1",restored:true,continuous:true,
      orders:[structuredClone(contractOrder)],observed_at_ns:"1790000000000000001"};
  }
  if(name==="settings_snapshot")return {proxy:{value:"direct",source:"desktop"}};
  if(name==="settings_preferences")return {preferences:{theme:"dark"}};
  if(name==="accounts_status")return {accounts:[{account_id:"ETH",venue:"binance",product:"PERP",revision:1}]};
  if(name==="accounts_observations")return {accounts:{ETH:window.reading}};
  if(name==="manual_live_contract" && args.request?.operation==="WITHDRAW"){
    window.withdrawn=args.request;return {status:"OK"};
  }
  if(name==="personal_activity"){
    window.activityReads=(window.activityReads??0)+1;
    if(args.limit!==25)throw Error("Wrong activity page size");
    if(args.cursor==="next-page")return {
      account:"ETH", revision:"9007199254740993",scope:{account:"ETH",writer_instance_id:window.writer??"fixture"},
      complete:true,unverified:[],requests:[
        {request_id:"waiting",state:"WAITING",available_actions:["WITHDRAW"]},
        {request_id:"cancelable",state:"ACKED",available_actions:["CANCEL"]}],
      orders:[{id:"o2",_request_id:"cancelable",instrument:"BTCUSDT",qty:"1",filled_qty:"0",
        state:"ACKED",venue_order_id:"2",cancelable:true,revision:"active",
        native_order:{order_type:"LIMIT",time_in_force:"GTC"}}]
    };
  }
  if(name==="personal_activity") return {
    account:"ETH", revision:"9007199254740993", scope:{account:"ETH",writer_instance_id:"fixture"},
    complete:false,reason:"MORE_REQUESTS",next_cursor:"next-page",unverified:[],requests:[
      {request_id:"submitted-on-eth",state:"REJECTED",write:"PROVEN_NOT_SENT",reason:"SERVICE_UNAVAILABLE"},
      {request_id:"r3",state:"AWAITING_JOURNAL",available_actions:[]},
      {request_id:"r1",state:"PARTIALLY_FILLED",write:"CONFIRMED",liability:"PARTIAL_AND_RESERVED"},
      {request_id:"r4",state:"FILLED",write:"CONFIRMED",liability:"BOOK_SETTLEMENT_DUE"},
      {request_id:"r2",state:"CANCELED",write:"CONFIRMED",liability:"SETTLEMENT_PENDING"}],
    orders:[{id:"s1",_strategy_id:"trend",_activity_rank:1,instrument:"prediction",venue:"polymarket",
      state:"FILLED",qty:"5",filled_qty:"5",created_ns:"1797868531956459000",
      fills:[{at_ns:1797868533000000000,qty:"5",price:"0.01",fee:"0.002475",fee_asset:"pUSD"}]},
      {id:"o1",_request_id:"r1",instrument:"ETHUSDT",qty:"1",filled_qty:"0.2",
      state:"PARTIALLY_FILLED",venue_order_id:"1",cancel_state:"CANCEL_POSSIBLY_SENT",
      cancelable:true,revision:"old",reserved_cash:"80.08",reserved_qty:"0",released:"0",
      native_order:{order_type:"LIMIT",time_in_force:"GTC"}}]
  };
  if(name==="personal_accounts") return {accounts:structuredClone(accounts)};
  if(name==="lanes_list")return {lanes:[],root:null,read_only:true};
  if(name==="contract_inbox" && args.operation==="list")return [];
  if(name==="manual_live_confirm"){
    if(args.id.startsWith("market-")){
      window.marketConfirms=(window.marketConfirms??0)+1;
      return new Promise((resolve,reject)=>window.finishMarket=status=>{
        delete window.finishMarket;
        if(status==="TIMEOUT")reject({code:"BRIDGE_TIMEOUT"});
        else resolve({status,market_only:true,request_id:"market-request"});
      });
    }
    window.orderConfirms=(window.orderConfirms??0)+1;
    return new Promise(resolve=>window.completeSubmit=()=>resolve({status:"ACCEPTED",execution_id:args.id==="import-review"?"imported-on-eth":"submitted-on-eth"}));
  }
  if(name==="manual_live_review"){
    if(window.staleBook)throw Error("Order not submitted · EXECUTION_BOOK_STALE");
    window.requests.push(args);
    if(window.marketPreview)return {market_only:true,id:"market-"+args.intent.single_execution.id,
      summary:"SOL market",review_sha256:"synthetic-market",status:"REVIEW_REQUIRED"};
    if(!window.marketReady && args.intent.execution.instrument==="SOLUSDT" && args.account==="ETH" &&
       args.intent.single_execution.order.order_type==="LIMIT" && !args.intent.single_execution.wait_policy)
      throw Error("EXECUTION_BOOK_SOURCE_PENDING");
    return new Promise(resolve=>window.completeReview=()=>resolve({
      id:window.importDraft?"import-review":"old-review",review_sha256:"synthetic",summary:"Old account review"}));
  }
  window.unexpected=name;
  throw Error(name);
}};
selectPersonalAccount("ETH");
const root=createRoot(document.querySelector("#root"));
window.reading={identity_comparison:"MATCH",credential_revision:1,last_matched_at_ns:"1790000000000000001",
  summary:{asset:"USDT",cash:"123.456",available:"0",locked:null,portfolio:null},
  balances:{current:true,assets:[{asset:"USDT",wallet:"123.456",available:"0"}]}};
window.settings=()=>{
  selectPersonalAccount("ETH");
  root.render(<QueryClientProvider client={client}>
    <SettingsPage language="en" onTheme={()=>{}}/></QueryClientProvider>);
};
window.changeAccountProduct=(product,venue)=>client.setQueryData(["accounts","status"],
  {accounts:[{account_id:"ETH",venue,product,revision:1}]});
window.replaceObservation=reading=>{
  window.reading=reading;
  client.setQueryData(["accounts","observations"],{accounts:{ETH:reading}});
};
window.changeObservation=(patch)=>{
  window.reading={...window.reading,...patch};
  client.setQueryData(["accounts","observations"],{accounts:{ETH:window.reading}});
};
window.activity=()=>root.render(<QueryClientProvider client={client}>
  <AccountActivity language="en" account="ETH" scope={["fixture"]}/></QueryClientProvider>);
window.contract=()=>root.render(<QueryClientProvider client={client}><ContractManagement language="zh" submitted="contract"/></QueryClientProvider>);
root.render(
  <QueryClientProvider client={client}><ManualLive language="en"/></QueryClientProvider>);
"""


def check_projected_assets(page, detail):
    """Exercise the real read-only bridge projection and Settings with synthetic segments."""
    sys.path.insert(0, str(DESKTOP / "bridge" / "tests"))
    from test_account_observation import AT, bridge, fixture, observed, prediction

    def show(record):
        record["credential_revision"] = 1
        page.evaluate("replaceObservation", bridge._project_observation(record))

    metrics = detail.locator(".metrics .metric strong")
    locked = detail.locator("dl.rows > div").filter(has_text="Locked by open orders").locator("dd")
    page.evaluate("changeAccountProduct('PERP','binance')")
    wallet = dict(asset="USDT", balance="3000", availableBalance="2400",
                  crossWalletBalance="3000", crossUnPnl="-1.25")
    position = dict(symbol="BTCUSDT", positionSide="BOTH", positionAmt="-0.01",
                    entryPrice="50000", markPrice="50125", unRealizedProfit="-1.25")
    perp = fixture(account_type=observed("USD_M"), balances=observed([wallet]), positions=observed([position]))
    show(perp)
    expect(metrics).to_have_text(["3000 USDT"])
    expect(detail.locator("tbody tr").first.locator("td")).to_have_text(["USDT", "3000", "2400"])
    expect(detail.locator("tbody tr").last.locator("td")).to_have_text(
        ["BTCUSDT", "BOTH", "-0.01", "50000", "50125", "-1.25"])
    expect(locked).to_have_text("—")
    expect(detail).not_to_contain_text("600 USDT")
    del wallet["availableBalance"]
    show(perp)
    expect(detail).to_contain_text("Balances are missing or out of date")
    expect(metrics).to_have_count(0)
    wallet.update(balance="0", availableBalance="0", crossWalletBalance="0", crossUnPnl="0")
    perp["segments"]["positions"] = observed([])
    show(perp)
    expect(metrics).to_have_text(["0 USDT"])
    expect(detail.locator("tbody tr td")).to_have_text(["USDT", "0", "0"])
    expect(locked).to_have_text("—")
    page.evaluate("changeAccountProduct('SPOT','binance')")
    spot = fixture(account_type=observed("SPOT"), balances=observed([
        dict(asset="USDT", free="10", locked="2"), dict(asset="DUST", free="0.000000000123", locked="0")]))
    show(spot)
    expect(locked).to_have_text("2 USDT")
    expect(detail.locator("tbody tr").last.locator("td")).to_have_text(["DUST", "0.000000000123", "0"])
    show(dict(spot, identity_comparison="MISMATCH"))
    expect(detail).to_contain_text("Balances and positions are hidden")
    expect(detail).not_to_contain_text("0.000000000123")
    expect(metrics).to_have_count(0)
    print("PASS projected USD-M signed position, absent vs zero, no inferred freeze, spot precision and identity")

    page.evaluate("changeAccountProduct('PREDICTION_CLAIM','polymarket')")
    record = prediction()
    partial = dict(status="STALE", error="MISSING_PAGE", partial_at_ns=AT,
                   partial_value=dict(status="PARTIAL", data=[dict(title="Known row", current_value="9")]))
    record["segments"]["positions"] = partial
    show(record)
    expect(detail).to_contain_text("Last complete read —")
    expect(detail).to_contain_text("Known row")
    expect(detail).to_contain_text("Positions incomplete or stale")
    expect(metrics).to_have_text(["12.0 pUSD"])
    expect(detail).not_to_contain_text("there are no positions")
    show(prediction())
    expect(metrics).to_have_text(["15.50 pUSD", "12.0 pUSD"])
    expect(detail).not_to_contain_text("Portfolio total unavailable")
    partial.update(value=prediction()["segments"]["positions"]["value"], observed_at_ns=1700000000000000000)
    show(record)
    expect(detail).to_contain_text("Last complete read 2023-11-14 22:13:20 UTC")
    expect(detail).to_contain_text("Portfolio total unavailable")
    expect(metrics).to_have_text(["12.0 pUSD"])
    record["segments"]["positions"] = observed([], coverage="COMPLETE_OPEN_POSITIONS")
    show(record)
    expect(metrics).to_have_text(["12.0 pUSD", "12.0 pUSD"])
    expect(detail).to_contain_text("Read successfully; there are no positions.")
    expect(detail).not_to_contain_text("Known row")
    expect(detail).not_to_contain_text("Positions incomplete or stale")
    print("PASS projected Polymarket first page loss, recovery, later loss, last complete time and verified empty")


def check(page, verify_refresh=False):
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.set_default_timeout(4000)
    page.route("**/*", lambda route: route.fulfill(
        content_type="text/html", body='<div id="root"></div>') if route.request.is_navigation_request()
        else route.abort())
    page.goto("https://fixture.invalid/")
    bundle = subprocess.check_output(["node", "-e", BUILD], cwd=DESKTOP, input=ENTRY.encode())
    page.add_script_tag(content=bundle.decode())
    label = lambda name: page.get_by_label(name, exact=True)
    button = lambda name: page.get_by_role("button", name=name, exact=True)
    account = page.locator(".personal-account-bar select")
    expect(account).to_have_value("ETH")
    base = label("Base asset")
    expect(base).to_have_count(0)
    page.evaluate("""rebind({ticket_defaults:{...accountsForTest(),spot_pair_scope:true,spot_pair_review:true,
        max_account_position_notional:'9007199254740993.00000001'}})""")
    expect(base).to_have_value("ETH")
    expect(label("Quote asset")).to_have_count(0)
    policy = page.locator("dl.rows > div")
    book = policy.filter(has_text="Manual book position cap")
    expect(book).to_contain_text("500 USDT")
    expect(book).to_contain_text("Set explicitly")
    ceiling = policy.filter(has_text="Account position cap")
    expect(ceiling).to_contain_text("9007199254740993.00000001 USDT")
    expect(ceiling).to_contain_text("Unknown source")
    side = page.locator("label").filter(has_text="Side").locator("select")
    side.select_option("SELL")
    label("Quantity").fill("1")
    label("Limit price").fill("2000")
    label("Assigned cost basis").fill("1700")
    page.get_by_role("checkbox", name="Allow delayed submission").check()
    label("Expiry (local time)").fill("2030-03-01T15:45")
    base.fill("USDT")
    expect(label("Quantity")).to_have_value("")
    expect(label("Limit price")).to_have_value("")
    expect(side).to_have_value("BUY")
    expect(page.get_by_role("checkbox", name="Allow delayed submission")).not_to_be_checked()
    label("Quantity").fill("1")
    label("Limit price").fill("10")
    button("Review order").click()
    expect(page.get_by_role("alert")).to_contain_text("distinct base")
    assert not page.evaluate("requests.length")
    base.fill("sol")
    expect(label("Expiry (local time)")).to_have_count(0)
    side.select_option("SELL")
    expect(label("Assigned cost basis")).to_have_value("")
    side.select_option("BUY")
    label("Quantity").fill("2")
    label("Limit price").fill("11")
    preview = page.locator(".dealing > .deal-grid aside dl")
    expect(preview).to_contain_text("SOL / USDT")
    expect(preview).to_contain_text("500 USDT · Set explicitly")
    expect(preview).not_to_contain_text("999999999999999999.99999999")
    expect(preview).not_to_contain_text("Ticket budget")
    button("Review order").click()
    page.wait_for_function("requests.length===1")
    expect(page.get_by_text("Unverified candidate.",exact=False)).to_be_visible()
    expect(page.get_by_role("alert")).to_contain_text("EXECUTION_BOOK_SOURCE_PENDING")
    expect(button("Confirm and submit")).to_have_count(0)
    candidate = page.evaluate("requests.pop()")
    assert candidate["account"] == "ETH"
    assert candidate["intent"]["execution"] == dict(venue="binance", product="SPOT",
        instrument="SOLUSDT", base="SOL", quote="USDT")
    assert candidate["intent"]["limits"]["max_position_notional"] == "500"
    assert candidate["intent"]["limits"]["fee_upper_bps"] == 10
    assert candidate["intent"]["single_execution"]["order"] == dict(side="BUY", quantity="2",
        price="11", order_type="LIMIT", time_in_force="GTC")
    assert "wait_policy" not in candidate["intent"]["single_execution"]
    page.evaluate("window.marketPreview=true")
    previous = None
    for status, message in [("MARKET_CHECKING","Market checks in progress"),
                            ("MARKET_JOURNAL","Saving market details"),
                            ("MARKET_PENDING","Market preparation pending"),
                            ("TIMEOUT","Market preparation unconfirmed"),
                            ("MARKET_SUBSCRIBED","Subscribed.")]:
        button("Review order").click()
        expect(button("Confirm and submit")).to_have_count(0)
        button("Prepare market data").click()
        execution = page.evaluate("requests.pop().intent.single_execution")
        assert execution["id"] != previous
        previous = execution["id"]
        if status == "MARKET_SUBSCRIBED":
            page.evaluate("window.marketPreview=false;window.marketReady=true;finishMarket('MARKET_SUBSCRIBED')")
            page.wait_for_function("requests.length===1")
            retry = page.evaluate("requests.pop().intent.single_execution")
            assert retry["id"] != previous and retry["order"] == execution["order"]
            page.evaluate("completeReview();window.marketReady=false")
            expect(button("Confirm and submit")).to_be_enabled()
            expect(page.get_by_role("status").filter(has_text="Review your order.")).to_be_visible()
            assert not page.evaluate("window.orderConfirms")
            button("Edit").click()
        else:
            page.evaluate("s=>finishMarket(s)",status)
            notice = page.get_by_role("alert" if status == "TIMEOUT" else "status").filter(has_text=message)
            expect(notice).to_contain_text("No order queued or submitted")
        expect(button("Prepare market data")).to_have_count(0)
        expect(button("Review order")).to_be_enabled()
        expect(label("Quantity")).to_have_value("2")
        expect(label("Limit price")).to_have_value("11")
        assert not page.evaluate("requests.length || window.orderConfirms")
    page.evaluate("rebind({service_status:'sync_unverified',ticket_defaults:{...accountsForTest(),spot_pair_review:false}})")
    expect(button("Review order")).to_be_disabled()
    expect(label("Quantity")).to_have_value("2")
    page.evaluate("rebind({service_status:'available',ticket_defaults:{...accountsForTest(),spot_pair_review:true}})")
    expect(base).to_have_value("sol")
    page.evaluate("window.marketPreview=false")
    page.get_by_role("checkbox", name="Allow delayed submission").check()
    button("Review order").click()
    page.wait_for_function("requests.length===1")
    assert page.evaluate("requests.pop().intent.single_execution.id") != previous
    page.evaluate("completeReview()")
    expect(button("Confirm and submit")).to_be_enabled()
    button("Edit").click()
    page.evaluate("window.marketPreview=true")
    button("Review order").click()
    button("Prepare market data").click()
    page.evaluate("requests.pop();choose('BTC')")
    expect(account).to_have_value("BTC")
    page.evaluate("finishMarket('MARKET_SUBSCRIBED');window.marketPreview=false")
    expect(page.get_by_text("Subscribed.",exact=False)).to_have_count(0)
    page.evaluate("choose('ETH')")
    expect(account).to_have_value("ETH")
    expect(page.get_by_text("Last submission",exact=False)).to_have_count(0)
    assert page.evaluate("marketConfirms===6 && !window.orderConfirms")
    base.fill("sol")
    label("Quantity").fill("2")
    label("Limit price").fill("11")
    print("PASS separate market review, timeout, fresh order approval and late response")
    original_policy = page.evaluate("accountsForTest()")
    order_type = page.locator("label").filter(has_text="Order type").locator("select")
    order_type.select_option("MARKET")
    label("Payment cap excluding fees").fill("40")
    base.fill("ada")
    expect(order_type).to_have_value("GTC")
    expect(label("Limit price")).to_have_value("")
    order_type.select_option("MARKET")
    expect(label("Payment cap excluding fees")).to_have_value("")
    label("Payment cap excluding fees").fill("23")
    label("Quantity").fill("3")
    button("Review order").click()
    page.wait_for_function("requests.length===1")
    old = page.evaluate("requests.pop().intent")
    assert old["execution"]["instrument"] == "ADAUSDT"
    assert old["limits"]["max_order"] == "23"
    assert "price" not in old["single_execution"]["order"]
    page.evaluate("rebind({ticket_defaults:{...accountsForTest(),max_order:'20'}})")
    expect(label("Quantity")).to_have_value("")
    page.evaluate("completeReview()")
    expect(button("Confirm and submit")).to_have_count(0)
    base.fill("ada")
    label("Quantity").fill("1")
    label("Limit price").fill("4")
    button("Review order").click()
    page.wait_for_function("requests.length===1")
    revised = page.evaluate("requests.pop().intent")
    assert revised["limits"]["max_order"] == "20"
    assert revised["single_execution"]["id"] != old["single_execution"]["id"]
    page.evaluate("completeReview()")
    expect(button("Confirm and submit")).to_be_enabled()
    page.evaluate("rebind({ticket_defaults:{...accountsForTest(),price_band_bps:25}})")
    expect(button("Confirm and submit")).to_have_count(0)
    page.evaluate("rebind({ticket_defaults:{...accountsForTest(),max_position_notional:null}})")
    expect(button("Review order")).to_be_disabled()
    expect(label("Position cap")).to_have_count(0)
    expect(page.get_by_role("alert")).to_contain_text("limits are incomplete")
    page.evaluate("d=>rebind({ticket_defaults:d})", original_policy)
    base.fill("sol")
    label("Quantity").fill("2")
    label("Limit price").fill("11")
    print("PASS separate candidate price, payment cap, refreshed policy and missing position limit")
    page.get_by_role("checkbox", name="Allow delayed submission").check()
    button("Review order").click()
    page.wait_for_function("requests.length===1")
    assert page.evaluate("requests.pop().intent.single_execution.wait_policy") == "UNTIL_DEADLINE"
    page.evaluate("rebind({ticket_defaults:{...accountsForTest(),spot_pair_scope:false,spot_pair_review:false}})")
    expect(base).to_have_count(0)
    page.evaluate("completeReview()")
    expect(button("Confirm and submit")).to_have_count(0)
    expect(label("Quantity")).to_have_value("")
    print("PASS spot candidate, locked quote, policy sources and revoked review")
    page.evaluate("choose(null)")
    expect(account).to_have_value("")
    button("Review order").click()
    expect(page.get_by_role("alert")).to_contain_text("Choose an account by alias")
    assert not page.evaluate("requests.length")
    account.select_option("ETH")
    page.evaluate("rebind({service_status:'control_unavailable',allowed_actions:['retry']})")
    expect(button("Retry query")).to_be_visible()
    expect(button("Connect / restore account")).to_have_count(0)
    button("Review order").click()
    expect(page.get_by_text("Account status unconfirmed.", exact=False)).to_be_visible()
    assert not page.evaluate("requests.length")
    page.evaluate("rebind({service_status:'available',allowed_actions:[]})")
    expect(page.get_by_text("ETH / USDT", exact=True).first).to_be_visible()
    order_type = page.locator("label").filter(has_text="Order type").locator("select")
    consent = page.get_by_role("checkbox", name="Allow delayed submission", exact=False)
    expect(consent).not_to_be_checked()
    deadline = page.locator('input[type="datetime-local"]')
    expect(deadline).to_have_count(0)
    assert consent.bounding_box()["width"] == 16
    consent.check()
    expect(deadline).to_be_visible()
    deadline.fill("2030-01-01T12:00")
    expect(consent).to_be_checked()
    order_type.select_option("MARKET")
    expect(deadline).to_have_count(0)
    expect(consent).to_have_count(0)
    order_type.select_option("GTC")
    expect(consent).not_to_be_checked()
    order_type.select_option("MARKET")
    label("Quantity").fill("0.02")
    cap = label("Payment cap excluding fees")
    expect(cap).to_have_value("")
    button("Review order").click()
    expect(page.get_by_role("alert")).to_contain_text("Payment cap")
    assert not page.evaluate("requests.length")
    cap.fill("50")
    button("Review order").click()
    page.wait_for_function("requests.length===1")
    first = page.evaluate("requests[0]")
    assert first["account"] == "ETH" and first["intent"]["limits"]["max_order"] == "50"
    assert first["intent"]["single_execution"]["order"]["quantity"] == "0.02"
    assert "wait_policy" not in first["intent"]["single_execution"]
    page.evaluate("completeReview()")
    button("Edit").click()
    side.select_option("SELL")
    label("Quantity").fill("1")
    button("Review order").click()
    page.wait_for_function("requests.length===2")
    page.evaluate("choose('BTC')")
    expect(account).to_have_value("BTC")
    page.evaluate("completeReview()")
    expect(label("Quantity")).to_have_value("")
    expect(side).to_have_value("BUY")
    expect(order_type).to_have_value("GTC")
    expect(button("Confirm and submit")).to_have_count(0)
    expect(button("Review order")).to_be_enabled()
    account.select_option("ETH")
    order_type.select_option("MARKET")
    expect(cap).to_have_value("")
    cap.fill("48")
    label("Quantity").fill("0.02")
    button("Review order").click()
    page.wait_for_function("requests.length===3")
    assert page.evaluate("requests[2].intent.single_execution.id") != first["intent"]["single_execution"]["id"]
    page.evaluate("rebind({credential_revision:2})")
    expect(order_type).to_have_value("GTC")
    page.evaluate("completeReview()")
    expect(button("Review order")).to_be_enabled()
    expect(button("Confirm and submit")).to_have_count(0)
    label("Quantity").fill("2")
    label("Limit price").fill("2000")
    consent.check()
    button("Review order").click()
    page.wait_for_function("requests.length===4")
    assert page.evaluate("requests[3].intent.single_execution.wait_policy") == "UNTIL_DEADLINE"
    page.evaluate("completeReview()")
    button("Edit").click()
    page.evaluate("rebind({environment:'PAPER'})")
    expect(label("Quantity")).to_have_value("")
    button("Review order").click()
    expect(page.get_by_role("alert")).to_contain_text("Choose a live account")
    assert page.evaluate("requests.length") == 4
    page.evaluate("rebind({environment:'LIVE'})")
    expect(page.get_by_role("alert")).to_have_count(0)
    side.select_option("SELL")
    label("Quantity").fill("3")
    page.evaluate("rebind({ticket_defaults:{...accountsForTest(),base:'SOL',instrument:'SOLUSDT'}})")
    expect(label("Quantity")).to_have_value("")
    expect(side).to_have_value("BUY")
    expect(page.get_by_text("SOL / USDT", exact=True).first).to_be_visible()
    order_type.select_option("MARKET")
    cap.fill("42")
    label("Quantity").fill("0.01")
    button("Review order").click()
    page.wait_for_function("requests.length===5")
    page.evaluate("completeReview()")
    button("Confirm and submit").click()
    page.wait_for_function("typeof completeSubmit==='function'")
    if verify_refresh:
        assert page.evaluate("!window.activityReads")
        page.evaluate("completeSubmit()")
        page.wait_for_function("window.activityReads===1")
        expect(page.get_by_text("rejected · Local trading service unavailable · proven not sent")).to_be_visible()
        button("Check original request").click()
        expect(page.get_by_text("Account orders")).to_be_visible()
        expect(page.get_by_text("awaiting journal")).to_be_visible()
        assert page.evaluate("activityReads===1 && orderConfirms===1") and not errors, errors
        page.evaluate("rebind({market_data_disconnected:true})")
        expect(page.get_by_text("Account synced · Market data disconnected")).to_be_visible()
        button("Agent proposals").click()
        expect(page.get_by_text("No pending proposals")).to_be_visible()
        button("Import Strategy").click()
        page.locator("summary").filter(has_text="Paste contract JSON").click()
        expect(page.get_by_text("No contract loaded", exact=True)).to_be_visible()
        editor = page.get_by_label("Contract JSON")
        import json
        action = dict(kind="CUSTOM_STRATEGY", language="PYTHON", name="five_shares", source_sha256="a"*64)
        contract = json.dumps(dict(schema="myrmeon-manual-contract/1", strategy=dict(program=dict(rules=[dict(action=action)]))))
        editor.fill(contract)
        button("Select Python file").click()
        expect(page.get_by_text("Verified", exact=True)).to_be_visible()
        expect(editor).to_have_value(contract)
        for name, contents in [("five_shares.py", b"pass"), ("broken.json", b"{")]:
            page.locator('input[accept=".json"]').set_input_files(dict(name=name, mimeType="text/plain", buffer=contents))
            expect(page.get_by_role("alert").first).to_be_visible()
            expect(editor).to_have_value(contract)
        editor.fill("")
        button("Order").click()
        expect(button("Review order")).to_be_visible()
        expect(page.get_by_text("Submission receipt")).to_have_count(0)
        assert page.evaluate("orderConfirms===1 && !window.unexpected")
        button("Import Strategy").click()
        if not page.locator("textarea").first.is_visible():
            page.locator("summary").filter(has_text="Paste contract JSON").click()
        page.locator("textarea").first.fill(page.evaluate("JSON.stringify(requests[4].intent)"))
        page.evaluate("window.staleBook=true;window.importDraft=true")
        button("Review strategy").click()
        expect(page.get_by_text("Order not submitted · Order book is out of date")).to_be_visible()
        page.evaluate("window.staleBook=false")
        button("Review strategy").click()
        page.wait_for_function("requests.length===6")
        page.evaluate("completeReview()")
        button("Confirm and submit").click()
        page.wait_for_function("orderConfirms===2")
        page.evaluate("completeSubmit()")
        expect(page.get_by_text("rejected · Trading gateway disconnected · proven not sent",exact=False)).to_be_visible()
        assert page.evaluate("activityReads===1 && receiptReads===1 && orderConfirms===2") and not errors, errors
        print("PASS independent tabs, disconnected feed, stale quote and original receipt after import")
        page.evaluate("""rebind({venue:"polymarket",product:"PREDICTION_CLAIM",market_data_disconnected:false,
            ticket_defaults:{...accountsForTest(),venue:"polymarket",product:"PREDICTION_CLAIM",instrument:"pm.fixture",
            claims:[{market:{id:"101",outcomes:["Yes","No"],positionIds:["512","513"]},asset_id:"512",
                     tick_size:"0.01",fee_upper_bps:10}]}})""")
        button("Order").click()
        expect(page.get_by_text("Polymarket · pm.fixture", exact=True)).to_have_count(0)
        button("Load public market").click()
        outcome = page.get_by_role("combobox", name="Outcome")
        expect(outcome).to_have_value("")
        outcome.select_option("512")
        expect(page.get_by_text("Tick size 0.001 · Published fee rate 21 bps",exact=False)).to_be_visible()
        label("Limit price").fill("0.391")
        label("Quantity").fill("5")
        button("Review order").click()
        page.wait_for_function("requests.length===7")
        draft = page.evaluate("requests[6].intent")
        assert draft["execution"]["tick_size"] == "0.001" and draft["limits"]["fee_upper_bps"] == 21
        assert page.evaluate("orderConfirms===2 && !window.unexpected") and not errors, errors
        print("PASS refreshed Polymarket tick size and fee replace earlier claim values")
        return
    page.evaluate("choose('BTC')")
    expect(account).to_have_value("BTC")
    page.evaluate("completeSubmit()")
    expect(page.get_by_text("old-review", exact=True)).to_have_count(0)
    expect(button("Review order")).to_be_enabled()
    account.select_option("ETH")
    expect(page.get_by_text("old-review", exact=True)).to_be_visible()
    expect(label("Quantity")).to_have_value("")
    page.evaluate("activity()")
    expect(page.get_by_text("Account orders")).to_be_visible()
    expect(page.get_by_text("awaiting journal")).to_be_visible()
    expect(button("Withdraw request")).to_have_count(0)
    rows = page.locator("button.order-line")
    expect(rows).to_have_count(6)
    expect(page.locator(".order-line:not(.order-activity .order-line)")).to_have_count(0)
    expect(button("Load more")).to_have_count(0)
    expect(button("Previous")).to_be_disabled()
    expect(page.get_by_text("r1", exact=True)).to_have_count(0)
    expect(rows.first).to_contain_text("Local trading service unavailable")
    expect(rows.nth(1)).to_contain_text("Strategy · trend")
    expect(rows.nth(1)).to_contain_text("Order created 2026-12-21 15:55:31.956 UTC")
    rows.nth(1).click()
    expect(page.locator(".order-detail")).to_contain_text("Block time 2026-12-21 15:55:33.000 UTC")
    expect(page.locator(".order-detail")).to_contain_text("5 @ 0.01 · Fee 0.002475 pUSD")
    order = rows.filter(has_text="ETHUSDT")
    expect(order).to_contain_text("0.2 / 1")
    expect(order).to_contain_text("Cancellation possibly sent")
    expect(order).to_contain_text("Partial fill, funds still reserved")
    expect(page.get_by_text("Settlement pending", exact=False)).to_be_visible()
    expect(page.get_by_text("Outstanding balance due on this book", exact=False)).to_be_visible()
    order.click()
    expect(page.locator(".order-detail")).to_contain_text("80.08")
    expect(page.locator(".order-detail")).to_contain_text("Do not resubmit")
    expect(button("Review cancellation")).to_have_count(0)
    print("PASS partial fill, unconfirmed cancellation, remaining hold and pending settlement")
    expect(page.locator(".order-detail")).to_contain_text("Original request · r1")
    button("Next").click()
    expect(rows).to_have_count(2)
    expect(page.get_by_text("Page 2")).to_be_visible()
    expect(button("Next")).to_be_disabled()
    expect(order).to_have_count(0)
    rows.filter(has_text="BTCUSDT").click()
    expect(button("Review cancellation")).to_be_visible()
    button("Pending").click()
    expect(rows).to_have_count(1)
    expect(button("Withdraw request")).to_be_visible()
    button("All").click()
    button("Previous").click()
    expect(rows).to_have_count(6)
    button("Next").click()
    button("Withdraw request").click()
    expect(rows).to_have_count(6)
    assert page.evaluate("withdrawn.request_id==='waiting' && withdrawn.account==='ETH'")
    page.evaluate("window.writer='restarted'")
    button("Next").click()
    expect(page.get_by_text("Orders changed. Refresh",exact=False)).to_be_visible()
    expect(rows).to_have_count(0)
    expect(button("Withdraw request")).to_have_count(0)
    button("Refresh").click()
    expect(rows).to_have_count(6)
    print("PASS mixed order history and fill details, request fallback, cursor navigation, withdrawal and writer restart")
    page.evaluate("contract()")
    button("查看刚提交的合同").click()
    row = page.locator("div").filter(has=page.get_by_text("contract-order", exact=True)).last
    for value in ("已成交 0.2 / 1", "撤单可能已发送", "部分成交，仍有预留", "80.08", "0.02"):
        expect(row).to_contain_text(value)
    expect(button("撤销此单")).to_have_count(0)
    page.evaluate("Object.assign(contractOrder,{cancel_state:'CANCEL_PROVEN_NOT_SENT',cancelable:false})")
    button("刷新合同状态").click()
    expect(row).to_contain_text("撤单确认未发送")
    expect(button("撤销此单")).to_have_count(0)
    page.evaluate("contractOrder.cancelable=true")
    button("刷新合同状态").click()
    expect(button("撤销此单")).to_be_visible()
    page.evaluate("Object.assign(contractOrder,{state:'CANCELED',liability:'SETTLEMENT_PENDING'})")
    button("刷新合同状态").click()
    expect(row).to_contain_text("待结算，仍需核对")
    expect(row).to_contain_text("撤单记录")
    expect(button("撤销此单")).to_have_count(0)
    assert not page.evaluate("window.historyRequest")
    page.get_by_text("订单历史",exact=True).click()
    page.wait_for_function("!!window.historyRequest")
    assert page.evaluate("window.historyRequest")==dict(operation="HISTORY",id="contract",section="orders",offset="0")
    print("PASS contract order, native cancellation permission, terminal settlement liability, on-demand history")
    page.evaluate("settings()")
    button("Accounts").click()
    detail = page.locator(".account-detail")
    expect(detail).to_contain_text("Wallet balance")
    expect(detail).to_contain_text("123.456")
    expect(detail.locator("tbody tr").first.locator("td").last).to_have_text("0")
    expect(detail).not_to_contain_text("null USDT")
    page.evaluate("""changeObservation({balances:{current:true,assets:[{asset:'USDT',wallet:'3000',available:'2400'}]},
      summary:{asset:'USDT',cash:'3000',available:'2400',locked:null,portfolio:null},
      positions:{complete:true,rows:[{symbol:'BTCUSDT',side:'BOTH',size:'-0.01',unrealized_pnl:'-1.25'}]}})""")
    for amount in ["3000","2400","-0.01","-1.25"]:
        expect(detail).to_contain_text(amount)
    expect(detail).not_to_contain_text("600 USDT")
    page.evaluate("changeObservation({identity_comparison:'MISMATCH'})")
    expect(detail).to_contain_text("Balances and positions are hidden")
    expect(detail).not_to_contain_text("3000")
    page.evaluate("changeObservation({identity_comparison:'MATCH',credential_revision:2})")
    expect(detail).to_contain_text("Balances and positions are hidden")
    page.evaluate("changeAccountProduct('PREDICTION_CLAIM','polymarket')")
    page.evaluate("""changeObservation({credential_revision:1,collateral:{current:true},
      summary:{asset:'pUSD',portfolio:null,cash:'10'},positions:{complete:false,open:1,status:'PARTIAL',last_complete_at_ns:'1700000000000000000',
      observed_at_ns:'1790000000000000001',rows:[{title:'Partial evidence',current_value:'9'}]}})""")
    expect(detail).to_contain_text("Portfolio total unavailable")
    expect(detail).to_contain_text("Partial evidence")
    expect(detail).to_contain_text("Partial read 2026")
    expect(detail).to_contain_text("Last complete read 2023-11-14 22:13:20 UTC")
    page.evaluate("""changeObservation({summary:{asset:'pUSD',portfolio:'1000',cash:'800'},
      positions:{complete:false,status:'STALE',rows:[{current_value:'200'}]}})""")
    expect(detail.locator(".metrics")).to_contain_text("800")
    expect(detail.locator(".metrics")).not_to_contain_text("1000")
    page.evaluate("changeObservation({positions:null})")
    expect(detail).to_contain_text("Portfolio total unavailable")
    expect(detail.locator(".metrics")).not_to_contain_text("1000")
    page.evaluate("changeObservation({collateral:{current:false}})")
    expect(detail).to_contain_text("Balances are missing or out of date")
    expect(detail.locator(".metrics")).to_have_count(0)
    print("PASS wallet vs available balance, hidden identity mismatch, partial position warning")
    check_projected_assets(page, detail)
    assert not page.evaluate("window.unexpected") and not errors, errors
    print("PASS fixed-quantity cap, account switch, credential rotation, late reviews and new IDs")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        try:
            check(browser.new_page())
            check(browser.new_page(), verify_refresh=True)
        finally:
            browser.close()
