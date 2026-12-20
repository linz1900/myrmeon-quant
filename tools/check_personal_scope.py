"""Offline component test using installed Chrome, Playwright, Node and desktop dependencies.

All IPC ends in the synthetic invoke handler. No app profile, local API or Tauri process.
"""
from pathlib import Path
import subprocess

from playwright.sync_api import sync_playwright, expect

DESKTOP = Path(__file__).resolve().parents[1] / "desktop"
BUILD = """
const esbuild = require('node:module').createRequire(require.resolve('vite'))('esbuild');
const bundle = esbuild.buildSync({
  stdin: { contents: require('fs').readFileSync(0,'utf8'), loader:'tsx', resolveDir:process.cwd() },
  loader:{'.png':'empty','.svg':'empty'}, write:false, bundle:true, jsx:'automatic', define:{'process.env.NODE_ENV':'"production"'}
});
process.stdout.write(bundle.outputFiles[0].contents);
"""
ENTRY = """
import {createRoot} from 'react-dom/client';
import {QueryClient, QueryClientProvider} from '@tanstack/react-query';
import {AccountActivity} from './src/pages/lane/OrderActivity';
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
window.rebind=patch=>{
  Object.assign(accounts[0],patch);
  client.setQueryData(["personal-accounts"],{accounts:structuredClone(accounts)});
};
window.__TAURI_INTERNALS__={invoke:async (name,args)=>{
  if(name==="settings_snapshot")return {proxy:{value:"direct",source:"desktop"}};
  if(name==="settings_preferences")return {preferences:{theme:"dark"}};
  if(name==="accounts_status")return {accounts:[{account_id:"ETH",venue:"binance",product:"PERP",revision:1}]};
  if(name==="accounts_observations")return {accounts:{ETH:window.reading}};
  if(name==="personal_activity") return {
    account:"ETH", revision:"9007199254740993", scope:{account:"ETH",writer_instance_id:"fixture"},
    complete:true,unverified:[],requests:[
      {request_id:"r3",state:"AWAITING_JOURNAL",available_actions:[]},
      {request_id:"r1",state:"PARTIALLY_FILLED",write:"CONFIRMED",liability:"PARTIAL_AND_RESERVED"},
      {request_id:"r4",state:"FILLED",write:"CONFIRMED",liability:"BOOK_SETTLEMENT_DUE"},
      {request_id:"r2",state:"CANCELED",write:"CONFIRMED",liability:"SETTLEMENT_PENDING"}],
    orders:[{id:"o1",_request_id:"r1",instrument:"ETHUSDT",qty:"1",filled_qty:"0.2",
      state:"PARTIALLY_FILLED",venue_order_id:"1",cancel_state:"CANCEL_POSSIBLY_SENT",
      cancelable:true,revision:"old",reserved_cash:"80.08",reserved_qty:"0",released:"0",
      native_order:{order_type:"LIMIT",time_in_force:"GTC"}}]
  };
  if(name==="personal_accounts") return {accounts:structuredClone(accounts)};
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
    return new Promise(resolve=>window.completeSubmit=()=>resolve({status:"ACCEPTED",execution_id:"submitted-on-eth"}));
  }
  if(name==="manual_live_review"){
    window.requests.push(args);
    if(window.marketPreview)return {market_only:true,id:"market-"+args.intent.single_execution.id,
      summary:"SOL market",review_sha256:"synthetic-market",status:"REVIEW_REQUIRED"};
    if(args.intent.execution.instrument==="SOLUSDT" && args.account==="ETH" &&
       args.intent.single_execution.order.order_type==="LIMIT" && !args.intent.single_execution.wait_policy)
      throw Error("EXECUTION_BOOK_SOURCE_PENDING");
    return new Promise(resolve=>window.completeReview=()=>resolve({
      id:"old-review",review_sha256:"synthetic",summary:"Old account review"}));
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
window.changeObservation=(patch)=>{
  window.reading={...window.reading,...patch};
  client.setQueryData(["accounts","observations"],{accounts:{ETH:window.reading}});
};
window.activity=()=>root.render(<QueryClientProvider client={client}>
  <AccountActivity language="en" account="ETH" scope={["fixture"]}/></QueryClientProvider>);
root.render(
  <QueryClientProvider client={client}><ManualLive language="en"/></QueryClientProvider>);
"""


def check(page):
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
    label("Expiry (local time)").fill("2030-03-01T15:45")
    page.get_by_role("checkbox", name="Allow automatic submission").check()
    base.fill("USDT")
    expect(label("Quantity")).to_have_value("")
    expect(label("Limit price")).to_have_value("")
    expect(side).to_have_value("BUY")
    expect(page.get_by_role("checkbox", name="Allow automatic submission")).not_to_be_checked()
    label("Quantity").fill("1")
    label("Limit price").fill("10")
    button("Review order").click()
    expect(page.get_by_role("alert")).to_contain_text("distinct base")
    assert not page.evaluate("requests.length")
    base.fill("sol")
    expect(label("Expiry (local time)")).not_to_have_value("2030-03-01T15:45")
    side.select_option("SELL")
    expect(label("Assigned cost basis")).to_have_value("")
    side.select_option("BUY")
    label("Quantity").fill("2")
    label("Limit price").fill("11")
    preview = page.locator(".deal-grid aside dl")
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
                            ("MARKET_JOURNAL","awaits journal confirmation"),
                            ("MARKET_PENDING","Market preparation pending"),
                            ("TIMEOUT","Market preparation unconfirmed"),
                            ("MARKET_SUBSCRIBED","Subscribed.")]:
        button("Review order").click()
        expect(button("Confirm and submit")).to_have_count(0)
        button("Prepare market data").click()
        execution = page.evaluate("requests.pop().intent.single_execution")
        assert execution["id"] != previous
        previous = execution["id"]
        page.evaluate("s=>finishMarket(s)",status)
        expect(page.get_by_role("alert")).to_contain_text(message)
        expect(page.get_by_role("alert")).to_contain_text("No order queued or submitted")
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
    page.get_by_role("checkbox", name="Allow automatic submission").check()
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
    page.get_by_role("checkbox", name="Allow automatic submission").check()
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
    consent = page.get_by_role("checkbox", name="Allow automatic submission", exact=False)
    expect(consent).not_to_be_checked()
    consent.check()
    order_type.select_option("MARKET")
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
    page.evaluate("choose('BTC')")
    expect(account).to_have_value("BTC")
    page.evaluate("completeSubmit()")
    expect(page.get_by_text("old-review", exact=True)).to_have_count(0)
    expect(button("Review order")).to_be_enabled()
    account.select_option("ETH")
    expect(page.get_by_text("old-review", exact=True)).to_be_visible()
    expect(label("Quantity")).to_have_value("")
    page.evaluate("activity()")
    expect(page.get_by_text("Personal orders on this account")).to_be_visible()
    expect(page.get_by_text("Strategy orders and other exchange orders are excluded",exact=False)).to_be_visible()
    expect(page.get_by_text("awaiting journal")).to_be_visible()
    expect(button("Withdraw request")).to_have_count(0)
    order = page.locator("button.order-line")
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
    expect(detail).to_contain_text("Asset readings hidden")
    expect(detail).not_to_contain_text("3000")
    page.evaluate("changeObservation({identity_comparison:'MATCH',credential_revision:2})")
    expect(detail).to_contain_text("Asset readings hidden")
    page.evaluate("changeAccountProduct('PREDICTION_CLAIM','polymarket')")
    page.evaluate("""changeObservation({credential_revision:1,collateral:{current:true},
      summary:{asset:'pUSD',portfolio:null,cash:'10'},positions:{complete:false,open:1,status:'PARTIAL',last_complete_at_ns:'1700000000000000000',
      observed_at_ns:'1790000000000000001',rows:[{title:'Partial evidence',current_value:'9'}]}})""")
    expect(detail).to_contain_text("Portfolio total unavailable")
    expect(detail).to_contain_text("Partial evidence")
    expect(detail).to_contain_text("Partial read 2026")
    expect(detail).to_contain_text("Last complete read 2023-11-14 22:13:20 UTC")
    print("PASS wallet vs available balance, hidden identity mismatch, partial position warning")
    assert not page.evaluate("window.unexpected") and not errors, errors
    print("PASS fixed-quantity cap, account switch, credential rotation, late reviews and new IDs")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        try:
            check(browser.new_page())
        finally:
            browser.close()
