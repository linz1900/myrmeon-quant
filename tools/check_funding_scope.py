"""Headless funding component checks with synthetic IPC and no desktop profile.

Requires Python Playwright, installed Chrome, Node and the desktop dependencies.
Run from the repository root with python tools/check_funding_scope.py.
"""
import json
import re
import subprocess
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

DESKTOP = Path(__file__).resolve().parents[1] / "desktop"
BUILD = """
const esbuild = require('node:module').createRequire(require.resolve('vite'))('esbuild');
const result = esbuild.buildSync({
  stdin: {contents:require('fs').readFileSync(0,'utf8'),loader:'tsx',resolveDir:process.cwd()},
  loader:{'.png':'empty','.svg':'empty'},write:false,outfile:'component.js',bundle:true,
  jsx:'automatic',define:{'process.env.NODE_ENV':'"production"'}
});
process.stdout.write(JSON.stringify(Object.fromEntries(
  result.outputFiles.map(f=>[require('path').extname(f.path), f.text]))));
"""
ENTRY = """
import {createRoot} from 'react-dom/client';
import {QueryClient, QueryClientProvider} from '@tanstack/react-query';
import './src/styles.css';
import {RefreshProvider,useRefreshSettings} from "./src/refresh";
import {TradingRecords} from './src/pages/lane/TradingRecords';
import {FundingPage} from './src/pages/lane/FundingPage';

const client = new QueryClient();
const root = createRoot(document.getElementById('root'));
const principal = "999999999999999999.00000001";
const personal = {credential_state:"verified",service_status:"available",connected:true,
  sync_ready:true,stopped:false,last_sync_at_ms:Date.now(),next_step:"CHECK_ACTIVITY"};
const receipts = new Map();
window.calls = [];
window.unexpected = [];
function Preference(){
  const {intervalMs,setIntervalMs}=useRefreshSettings();
  return <button id="interval" onClick={()=>setIntervalMs(intervalMs ? 0 : 5000)}>{intervalMs}</button>;
}
window.mount = (account_id,language="en",environment="live",strategyId="alpha") => {
  root.render(<QueryClientProvider client={client}>
    <RefreshProvider><Preference/><FundingPage scope={{account_id,environment}} language={language} strategyId={strategyId}
      controlled={account_id==="controlled"}/>
    </RefreshProvider>
  </QueryClientProvider>);
};
function view({account_id,environment}) {
  const base = {account_id,environment,asset:"USDT",revision:"1",observed_at_ms:Date.now(),
    stage:"READY",manual_free:principal,managed_principal:"0",allocatable:null,
    in_transit:null,loss:null,blocked_reasons:[],missing_evidence:[],books:[],tasks:[],strategies:[]};
  const grant = {grant_id:"grant",remaining:principal,expires_at_ms:Date.now()+86400000,
    revoked:false};
  if(account_id==="fixed" && environment==="paper") return {...base, paper_fixed_cap:"500",
    manual_free:null,managed_principal:null,allowed_actions:["paper_once"],contracts:["prepared"]};
  if(environment==="paper") return {...base,grant,approvals:[],allowed_actions:["paper_once"],contracts:["prepared"],
    strategies:["alpha"],tasks:["main"],books:[{allocation_id:"book",task_id:"main",
    strategy_id:"alpha",principal,allowed_actions:["contract_check","paper_once"],blocked_reasons:[]}]};
  if(account_id==="poly-funded") return {...view({account_id:"poly-ok",environment}),account_id,
    asset:"pUSD",manual_free:"200",allocatable:"142.81",grant,strategies:["alpha"],tasks:["main"],
    allowed_actions:["allocate"],blocked_reasons:[]};
  if(account_id.startsWith("poly-")) return {...base,asset:null,manual_free:null,allowed_actions:[],
    blocked_reasons:["LIVE_FUNDING_READ_ONLY"],personal:{...personal,product:"PREDICTION_CLAIM",account_snapshot:{
      source:"ACCOUNT_WATCH",asset:"pUSD",observed_at_ms:account_id==="poly-ok"?Date.now():null,
      available:"1234.000001",locked:"0",total:"1234.000001",external_hold:null,external_count:0,
      open_orders:1,settlement_pending:false,other_assets:[{asset:"pm.sample",available:"3.14",
      total:"4.14",locked:"1",external_hold:"1"}]}}};
  if(account_id==="readonly") return {...base,personal,allowed_actions:[],
    blocked_reasons:["LIVE_FUNDING_READ_ONLY"]};
  if(account_id==="conflict") return {...base,personal,allowed_actions:["authorize","allocate"],
    blocked_reasons:["LIVE_FUNDING_READ_ONLY"]};
  if(account_id==="same") return {...base,personal,allowed_actions:["authorize","paper_once","paper_recovery"]};
  if(account_id==="controlled") return {...base,allowed_actions:["authorize"]};
  if(account_id.startsWith("totals-")) {
    const books=["alpha","beta"].map((id,i)=>({allocation_id:id,strategy_id:id,task_id:"main",
      principal:"100",initial_principal:"100",free:"100",committed:"100",surplus:"0",
      profit:i ? (account_id==="totals-missing" ? null : "-4.25") : "10.5",
      allowed_actions:[],blocked_reasons:[]}));
    return {...base,grant,personal,books,strategies:["alpha","beta"],tasks:["main"],allowed_actions:[],
      stage:account_id==="totals-stale" ? "STALE" : "READY"};
  }
  if(account_id==="allocated") return {...base,personal,grant,strategies:["alpha","beta"],
    tasks:["main"],allocatable:principal,allowed_actions:["allocate"]};
  return {...base,personal,allowed_actions:["authorize"]};
}
window.showPaper = () => root.render(<QueryClientProvider client={client}>
  <RefreshProvider><TradingRecords language="en" mode="PAPER"/></RefreshProvider>
</QueryClientProvider>);
let stage="ACTIVE";
window.__TAURI_INTERNALS__ = {invoke:async (name,args={})=>{
  const {request}=args;
  if(name.startsWith("lanes_") || name==="paper_strategy_stop"){
    calls.push({name,...args});
    if(name==="lanes_list") return {lanes:[{lane_id:"sim",mode:"PAPER",strategies:["demo"],files:[]}]};
    if(name==="lanes_installations") return {available:true,installations:[
      {install_id:"first",strategy_id:"demo",strategy_version:"1",stage}]};
    if(name==="lanes_history") return {available:false,error:"HISTORY_DURABLE_PREFIX_UNAVAILABLE"};
    if(name==="paper_strategy_stop" && args.laneId==="sim" && args.strategyId==="demo"){
      stage="STOPPED";
      return {available:true,reply:{ok:true,strategy:"demo",strategy_stopped:true}};
    }
  }
  calls.push({name,...structuredClone(request)});
  const {account_id,environment,input,review_id} = request;
  const key = environment + "/" + account_id;
  if(name==="funding_view") {
    const result=view(request);
    if(environment==="paper" && receipts.has(key)) result.operation=receipts.get(key);
    return result;
  }
  if(name==="funding_status") return receipts.get(key) ?? null;
  if(name==="funding_preview") {
    const changes = {asset:"USDT",fee:"0",amount:input.amount ?? input.max_principal ?? "0"};
    if(account_id==="poly-funded") Object.assign(changes,{asset:"pUSD",limited_by:"funding_limit"});
    if(input.action==="authorize") Object.assign(changes,{
      strategies:JSON.stringify({[input.task_id]:input.strategy_ids})});
    const row = {action:input.action,review_id:"review-"+calls.length,digest:"digest-"+calls.length,
      expires_at_ms:Date.now()+(account_id==="expiry"?1200:60000),warnings:[],changes};
    if(account_id==="slow") return new Promise(resolve=>window.releaseReview=()=>resolve(row));
    return row;
  }
  if(name==="funding_confirm") {
    const row = {operation_id:review_id,stage:"UNKNOWN",action:"authorize",command_ids:[review_id]};
    receipts.set(key,row);
    if(environment==="paper" && account_id==="fixed"){
      receipts.set(key,{...row,stage:"DURABLE",action:"paper_once"});
      return {...row,stage:"PENDING",action:"paper_once"};
    }
    if(account_id==="late" || account_id==="stalled") return new Promise(resolve=>window.releaseConfirm=()=>resolve({...row,stage:"DURABLE"}));
    if(account_id==="follow") {
      receipts.set(key,{...row,stage:"DURABLE"});
      return {...row,stage:"PENDING"};
    }
    if(["DURABLE","REJECTED","PARTIAL"].includes(account_id)) {
      const result = {...row,stage:account_id};
      receipts.set(key,result);
      return result;
    }
    if(account_id==="timeout") throw {code:"BRIDGE_TIMEOUT"};
  }
  unexpected.push(name);
  throw Error(name);
}};
"""


def check(page):
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.set_default_timeout(5000)
    page.route("**/*", lambda route: route.fulfill(
        content_type="text/html", body='<div id="root"></div>')
        if route.request.url == "https://fixture.invalid/" else route.abort())
    page.goto("https://fixture.invalid/")
    files = json.loads(subprocess.check_output(["node", "-e", BUILD], cwd=DESKTOP, input=ENTRY.encode()))
    page.add_style_tag(content=files[".css"])
    page.add_script_tag(content=files[".js"])
    dialog = page.get_by_role("dialog")
    amount = dialog.locator('input[name="amount"]')
    confirm = dialog.get_by_role("button", name=re.compile(r"^(Confirm|确认) ·"))
    principal = "999999999999999999.00000001"

    def button(label):
        return page.get_by_role("button", name=label, exact=True)

    def mount(account, lang="en", environment="live", strategy="alpha"):
        page.evaluate("args => mount(...args)", [account, lang, environment, strategy])
        expect(page.locator(".fund-head").first).to_contain_text(account + (" · pUSD" if account.startswith("poly-") else " · USDT"))
        expect(dialog).to_have_count(0)

    def requests(method):
        return page.evaluate("method=>calls.filter(c=>c.name===method)", "funding_" + method)

    def fits():
        assert page.evaluate("""[document.documentElement,...document.querySelectorAll('dialog[open]')]
          .every(node=>node.scrollWidth<=node.clientWidth+1)"""), "horizontal overflow"

    def start(account):
        mount(account)
        button("Set up strategy funding").click()
        amount.fill(principal)
        button("Review impact").click()

    for account in ("readonly", "conflict"):
        mount(account)
        expect(page.get_by_text("Account checks")).to_be_visible()
        expect(page.locator(".fund-warning")).to_contain_text("Status only")
        expect(button("Set up strategy funding")).to_have_count(0)
        expect(button("Allocate principal")).to_have_count(0)
        expect(page.locator(".fund-primary")).to_have_count(0)
    assert not requests("preview") and not requests("confirm") and not requests("status")
    print("PASS read-only personal account")

    mount("poly-ok")
    expect(page.get_by_text("Strategy allocations are unavailable.", exact=False)).to_be_visible()
    expect(page.get_by_text("1,234.000001", exact=True).first).to_be_visible()
    page.get_by_text("Outcome tokens").click()
    expect(page.get_by_text("pm.sample")).to_be_visible()
    expect(button("Set up strategy funding")).to_have_count(0)
    before = len(requests("view"))
    button("Refresh").click()
    page.wait_for_function("n=>calls.filter(c=>c.name==='funding_view').length>n", arg=before)
    mount("poly-missing", "zh")
    expect(button("查看交易记录")).to_be_visible()
    expect(page.get_by_text("账户快照", exact=False)).to_have_count(0)
    expect(page.get_by_text("1,234.000001", exact=True)).to_have_count(0)
    assert len(requests("view")) == before + 2
    assert not requests("status") and not requests("preview") and not requests("confirm")
    print("PASS prediction snapshot, unknown data and single refresh")

    mount("poly-funded")
    expect(page.get_by_text("142.81", exact=True)).to_be_visible()
    expect(page.get_by_text("Strategy allocations are unavailable.", exact=False)).to_have_count(0)
    page.get_by_text("Account snapshot", exact=False).first.click()
    expect(page.get_by_text("1,234.000001", exact=True).first).to_be_visible()
    button("Allocate principal").click()
    expect(dialog).to_contain_text("142.81")
    amount.fill("90")
    button("Review impact").click()
    expect(dialog).to_contain_text("Available after holds and fee reserves")
    button("Cancel").click()
    print("PASS personal pUSD wallet distinct from principal limit")

    mount("controlled")
    button("Set up strategy funding").click()
    expect(dialog.locator('input[name="rate"]')).to_have_count(0)
    amount.fill("500")
    button("Review impact").click()
    expect(confirm).to_be_enabled()
    assert "max_reinvest_bps" not in requests("preview")[-1]["input"]
    button("Cancel").click()
    print("PASS controlled grant covers principal only")

    page.set_viewport_size({"width": 360, "height": 680})
    mount("first", "zh")
    expect(page.locator(".fund-kpi")).to_contain_text("999,999,999,999,999,999.00000001")
    fits()
    button("给策略分配资金").click()
    expect(dialog.locator('input[name="rate"]')).to_have_count(0)
    amount.fill(principal)
    amount.press("Enter")
    expect(confirm).to_be_enabled()
    expect(dialog.locator("dl")).to_contain_text(principal)
    expect(dialog.locator("dl")).to_contain_text("alpha")
    fits()
    proposal = requests("preview")[-1]
    assert (proposal["account_id"], proposal["environment"]) == ("first", "live")
    terms = proposal["input"]
    assert terms["max_principal"] == terms["task_limit"] == principal
    assert terms["strategy_ids"] == ["alpha"] and terms["task_id"]
    assert "max_reinvest_bps" not in terms and not terms["allow_additional_principal"]
    assert not terms["allow_rotation"]
    button("返回修改").click()
    expect(amount).to_have_value(principal)
    page.keyboard.press("Escape")
    expect(dialog).to_have_count(0)
    assert not requests("confirm")
    print("PASS first grant, amount only, Chinese, exact cash and 360px")

    mount("allocated", strategy="other")
    expect(page.locator(".fund-warning")).to_contain_text("outside this grant")
    button("Allocate principal").click()
    expect(button("Review impact")).to_be_disabled()
    button("Cancel").click()
    mount("allocated", strategy="beta")
    button("Allocate principal").click()
    amount.fill("0.00000001")
    button("Review impact").click()
    expect(confirm).to_be_enabled()
    allocation = requests("preview")[-1]["input"]
    assert (allocation["strategy_id"], allocation["amount"]) == ("beta", "0.00000001")
    button("Cancel").click()
    print("PASS grant scope and exact allocation amount")

    start("expiry")
    expect(confirm).to_be_enabled()
    expect(confirm).to_be_disabled()
    expect(dialog).to_contain_text("Review expired")
    button("Cancel").click()
    start("slow")
    page.wait_for_function("!!window.releaseReview")
    expect(dialog).to_contain_text("Checking the preview")
    mount("readonly")
    page.evaluate("releaseReview()")
    expect(dialog).to_have_count(0)
    assert not requests("confirm")
    start("late")
    confirm.click()
    page.wait_for_function("!!window.releaseConfirm")
    expect(dialog).to_contain_text("Waiting for confirmation")
    mount("readonly")
    page.evaluate("releaseConfirm()")
    expect(page.locator(".funding")).not_to_contain_text("Recorded")
    assert len(requests("confirm")) == 1
    print("PASS expiry, switched account and late preview/confirmation")

    start("timeout")
    confirm.click()
    expect(dialog).to_contain_text("Outcome unknown")
    original = requests("confirm")[-1]
    assert original["account_id"] == "timeout"
    assert set(original) == {"name", "environment", "account_id", "review_id", "digest"}
    assert original["digest"] == original["review_id"].replace("review-", "digest-")
    button("Check original operation").click()
    expect(dialog.get_by_role("heading", name="Unknown")).to_be_visible()
    assert any(row.get("operation_id") == original["review_id"] for row in requests("status"))
    button("Close").click()
    expect(button("Set up strategy funding")).to_be_disabled()
    mount("readonly")
    mount("timeout")
    expect(page.locator(".fund-warning")).to_contain_text(original["review_id"])
    expect(button("Set up strategy funding")).to_be_disabled()
    button("Recheck operation").click()
    page.wait_for_function("""id=>calls.filter(r=>r.name==='funding_status' && r.operation_id===id)
      .length>=2""", arg=original["review_id"])
    assert len(requests("confirm")) == 2
    print("PASS unknown receipt, original-ID recheck after reopen, no duplicate submission")

    start("follow")
    confirm.click()
    expect(dialog.get_by_role("heading", name="Recorded", exact=True)).to_be_visible()
    button("Close").click()
    assert len([r for r in requests("status") if r["account_id"] == "follow" and r.get("operation_id")]) == 1
    print("PASS pending dialog follows the original durable receipt")

    mount("fixed", environment="paper")
    expect(page.locator(".funding")).to_contain_text("Simulation capital limit · 500 USDT")
    expect(page.locator(".funding")).not_to_contain_text("Manual free")
    button("Refresh").click()
    page.wait_for_function("()=>calls.filter(c=>c.account_id==='fixed' && c.name==='funding_view').length===2")
    assert not [c for c in requests("status") if c["account_id"]=="fixed"]
    assert not [c for c in requests("confirm") if c["account_id"]=="fixed"]
    print("PASS fixed Paper cap and manual refresh of funds and receipts without writes")

    page.clock.install()
    page.evaluate("delete window.releaseConfirm")
    start("stalled")
    confirm.click()
    page.wait_for_function("!!window.releaseConfirm")
    page.clock.fast_forward(31000)
    expect(dialog).to_contain_text("Timed out. Outcome unknown")
    button("Check original operation").click()
    expect(dialog.get_by_role("heading", name="Unknown")).to_be_visible()
    page.evaluate("releaseConfirm()")
    expect(dialog.get_by_role("heading", name="Unknown")).to_be_visible()
    assert len(requests("confirm")) == 4
    print("PASS stalled confirmation bounded, late reply ignored after original-ID lookup")

    mount("same", environment="paper")
    expect(button("Run prepared contract once")).to_be_visible()
    expect(button("Paper recovery · No matching approval")).to_be_disabled()
    page.get_by_text("Contract and revisions", exact=True).click()
    button("Check contract").click()
    expect(dialog.locator('select[name="kind"] option')).to_have_count(1)
    expect(dialog.locator('select[name="kind"]')).to_have_value("SINGLE_EXECUTION")
    dialog.locator('input[name="minutes"]').fill("5")
    button("Review impact").click()
    expect(confirm).to_be_enabled()
    assert requests("preview")[-1]["environment"] == "paper"
    mount("same")
    expect(button("Run prepared contract once")).to_have_count(0)
    expect(button("Paper recovery")).to_have_count(0)
    expect(button("Set up strategy funding")).to_be_visible()
    assert not [c for c in requests("confirm") if c["environment"] == "paper"]
    mount("fixed", environment="paper")
    button("Run prepared contract once").click()
    button("Review impact").click()
    before = len(requests("view"))
    confirm.click()
    expect(dialog.get_by_role("heading", name="Recorded", exact=True)).to_be_visible()
    button("Close").click()
    page.clock.fast_forward(10000)
    assert len(requests("view")) == before + 1
    assert requests("view")[-1]["operation_id"] == requests("confirm")[-1]["review_id"]
    assert not [c for c in requests("status") if c["environment"]=="paper"]
    print("PASS prepared Paper receipt resolved by one scoped funding read")
    for stage in ("DURABLE", "REJECTED", "PARTIAL"):
        start(stage)
        expect(confirm).to_be_enabled()
        def counts():
            return [sum(r["account_id"] == stage for r in requests(m)) for m in ("confirm", "view", "status")]
        assert counts() == [0, 1, 1], counts()
        confirm.click()
        page.wait_for_function("id=>calls.filter(c=>c.name==='funding_view' && c.account_id===id).length>=2", arg=stage)
        assert counts() == [1, 2, 1], counts()
        button("Close").click()
        page.clock.fast_forward(5000)
        if stage == "PARTIAL":
            page.wait_for_function("id=>calls.some(c=>c.name==='funding_status' && c.account_id===id && c.operation_id)", arg=stage)
        assert counts() == [1, 2, 1 + int(stage == "PARTIAL")], counts()
    print("PASS one post-submit read, receipt reuse, no idle reads, bounded partial recheck")
    def counts_for_idle():
        return [sum(r["account_id"] == "idle" for r in requests(m)) for m in ("view", "status")]
    mount("idle")
    expect(button("Set up strategy funding")).to_be_visible()
    interval = page.locator("#interval")
    expect(interval).to_have_text("0")
    page.clock.fast_forward(6000)
    assert counts_for_idle() == [1, 1]
    interval.click()
    expect(interval).to_have_text("5000")
    page.clock.fast_forward(5100)
    assert counts_for_idle() == [2, 2]
    interval.click()
    expect(interval).to_have_text("0")
    page.clock.fast_forward(10000)
    assert counts_for_idle() == [2, 2]
    print("PASS default off, chosen interval and disabling refresh")
    page.evaluate("showPaper()")
    expect(page.locator(".run-state")).to_have_text("Running")
    page.once("dialog", lambda d: d.accept())
    button("Stop strategy").click()
    expect(page.locator(".run-state")).to_have_text("Stopped")
    expect(button("Stop strategy")).to_have_count(0)
    page.get_by_text("How to restart", exact=True).click()
    expect(page.get_by_text("Ask your agent", exact=False)).to_be_visible()
    assert page.evaluate("calls.filter(c=>c.name==='paper_strategy_stop').length===1")
    assert page.evaluate("calls.filter(c=>c.name==='lanes_installations').length===2")
    print("PASS Paper stop updates stage and restart guidance without resubmitting")
    mount("totals-complete")
    expect(page.locator(".fund-kpi .fund-profit")).to_have_text("6.25")
    expect(page.locator(".fund-list .loss")).to_have_text("-4.25")
    page.locator(".fund-list button").last.click()
    expect(page.locator(".fund-performance strong").first).to_have_text("-4.25%")
    fits()
    mount("totals-stale")
    expect(page.locator(".fund-kpi .fund-profit")).to_have_text("—")
    mount("totals-missing", "zh")
    expect(page.locator(".fund-kpi .fund-profit")).to_have_text("—")
    expect(page.locator(".fund-profit-note")).to_contain_text("暂不显示合计")
    print("PASS signed strategy total, selection, stale and incomplete account switch")
    assert not page.evaluate("unexpected") and not errors, errors
    print("PASS paper contract kind, same account ID across environments")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        try:
            check(browser.new_page(service_workers="block"))
        finally:
            browser.close()
