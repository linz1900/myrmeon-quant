// Run via check_account_orders.py. The only input is the synthetic bridge projection.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const input = JSON.parse(readFileSync(0, "utf8"));
const entry = `
import {createRoot} from 'react-dom/client';
import {QueryClient, QueryClientProvider} from '@tanstack/react-query';
import {ManualLive} from './src/pages/lane/ManualLive';
import {TradingRecords} from './src/pages/lane/TradingRecords';
import {RefreshProvider} from './src/refresh';
import {selectPersonalAccount} from './src/personalAccounts';
import {activitySnapshot, orderReceipt, orderStatusMatches} from './src/pages/lane/accountOrders';
import {contractPage} from './src/pages/lane/contractPage';

window.helpers={activitySnapshot,orderReceipt,orderStatusMatches,contractPage};
const accounts=["demo","second"].map(account_id=>({
  account_id, alias:account_id, venue:"binance", product:"SPOT", environment:"LIVE_CONTROLLED",
  credential_revision:1, service_status:"available", allowed_actions:[],
  market_data_disconnected:account_id==="demo",
  service_control:account_id==="demo"?{restore_epoch:2,recovery_basis:"PERSONAL_LIABILITY_ONLY",
    current_resources_required:true,account_sync_ready:true,recovery_proof:{
      local_order_coverage:true,account_history:false,reverse_inventory:false}}:null
}));
window.calls=[];
window.__TAURI_INTERNALS__={invoke:async (name,args)=>{
  calls.push([name,args]);
  if(name==="personal_accounts")return {accounts};
  if(name==="lanes_list")return {lanes:window.liveLane?[{...window.liveLane}]:[],root:null,read_only:true};
  if(name==="lanes_installations")return {available:true,installations:[]};
  if(name==="lanes_versions"){
    const current={strategy_id:args.strategyId,stage:"STOPPED"};
    if(args.strategyId==="sample")current.receipt_recovery={
      schema:"myrmeon-paper-receipt-recovery/1",status:"BLOCKED",
      reason:"RESUME_CONFIRMATION_UNVERIFIED",delivery:"UNKNOWN",send_authority:false
    };
    const held=args.strategyId==="sibling";
    const book_recovery=window.reconciling?{
      schema:"myrmeon-paper-book-recovery/1",strategy_id:args.strategyId,restore_epoch:2,
      sending_stopped:true,economic_restore_complete:false,order_count:held?1:0,
      reserved:held?[{asset:"USDT",amount:"101"}]:[],economic_sequence:13,
      journal_durable:window.reconciling==="pending"?12:13
    }:undefined;
    return {available:true,data:{strategies:[current],book_recovery}};
  }
  if(name==="lanes_strategy")return {available:true,view:{strategy_id:args.strategyId},data:args.section==="fills"?[]:{}};
  if(name==="lanes_live_records" && window.liveLane){
    if(window.liveFailure==="unavailable")return {available:false,error:"HISTORY_QUERY_TIMEOUT"};
    if(window.liveFailure==="transport")throw Error("BRIDGE_UNAVAILABLE");
    const {lane_id,account}=window.liveLane;
    const record=(data,next_offset=null)=>({available:true,source:"journal",view:{lane_id,account},data,next_offset});
    const performance=record(account==="demo"?
      {quote_asset:"USD",net_realized_pnl:"3.99999998",fees_paid:"0.00000002"}:
      {quote_asset:"USD",net_realized_pnl:null,fees_paid:"2",realized_pnl_status:"PARTIAL",
       fees_paid_by_asset:[{amount:"2",asset:"USD"},{amount:"0.02",asset:"BNB"}],
       pending_fees_by_asset:[{amount:"0.001",asset:"USD"}],unavailable_reasons:["FILL_PENDING_SETTLEMENT"]});
    const assets=record({balances:[{asset:"USD",free:account==="demo"?"357":"469"}]});
    if(window.liveFailure==="identity")assets.view.account="demo";
    const fills=record([{instrument:account+"-fill-0"}],25);
    fills.view.order_scope=window.manualBook?"LIVE_MANUAL_BOOK":"LIVE_STRATEGY";
    performance.view.strategy_id=window.manualBook?"desk-tickets":"verified-owner";
    const selected=args.section==="performance"?performance:args.offset===0?fills:
      record([{instrument:account+"-fill-"+args.offset}]);
    return {available:true,performance,assets,fills,selected};
  }
  if(name==="contract_inbox" && args.operation==="list")return [];
  if(name==="funding_view")throw Error("No funding view for the second account");
  if(name==="personal_activity")return args.account==="demo"?structuredClone(activity):
    {account:"second",complete:false,orders:[],requests:[],unverified:[],reason:"ACTIVITY_QUERY_UNAVAILABLE"};
  if(name==="manual_live_contract" && args.request==null)return structuredClone(receipts);
  if(name==="manual_live_contract" && args.request?.operation==="STATUS")return structuredClone(window.reply);
  if(name==="manual_live_contract" && args.request?.operation==="HISTORY" && args.request.id===window.reply.id){
    return structuredClone(window.journal[args.request.section+args.request.offset]);
  }
  window.unexpected=name;
  throw Error(name);
}};
selectPersonalAccount("demo");
const root=createRoot(document.querySelector("#root"));
window.show=(language)=>{
 const client=new QueryClient();
 root.render(<QueryClientProvider key={language} client={client}><ManualLive language={language} initialPage="history"/></QueryClientProvider>);
};
window.showRecords=(mode="LIVE")=>{
 const client=new QueryClient();
 window.liveLane={lane_id:"same-lane",mode,account:"demo",principal:"synthetic",generation:1,
   strategies:["sample","sibling"],venue:"local",product:"SPOT",instrument:"USD",files:[],read_only:true};
 window.changeLaneAccount=()=>{
   window.liveLane={...window.liveLane,account:"second"};
   client.setQueryData(["lanes"],{lanes:[{...window.liveLane}],root:null,read_only:true});
 };
 root.render(<QueryClientProvider key={mode} client={client}><RefreshProvider>
   <TradingRecords language="en" mode={mode}/>
 </RefreshProvider></QueryClientProvider>);
};
show("en");
`;
const bundle = esbuild.buildSync({
  stdin: { contents: entry, loader: "tsx", resolveDir: process.cwd() },
  loader: { ".png": "empty", ".svg": "empty", ".css": "empty" },
  write: false, bundle: true, jsx: "automatic", define: { "process.env.NODE_ENV": '"production"' }
});
const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
try {
  const page = await browser.newPage({ offline: true });
  const errors = [];
  page.on("pageerror", e => { errors.push(String(e)); console.error(e); });
  page.setDefaultTimeout(5000);
  await page.route("**/*", route => route.request().isNavigationRequest()
    ? route.fulfill({ contentType: "text/html", body: '<div id="root"></div>' }) : route.abort());
  await page.goto("https://fixture.invalid/");
  for (const file of ["src/styles.css", "src/pages/lane/ManualLive.css", "src/pages/lane/TradingRecords.css"]) {
    await page.addStyleTag({content:readFileSync(file, "utf8")});
  }
  await page.evaluate(data => {
    Object.assign(window,data);
    // Current book observations are deliberately unrelated to the original contract.
    Object.assign(window.reply,{balances:[{asset:"BOOK_ONLY",free:"999"}],positions:[{asset:"BOOK_ONLY",quantity:"9"}],
      unsettled:true,execution_metrics:{unresolved_orders:999}});
    journal.orders0.execution_metrics.unresolved_orders=1;
    journal.fills0.execution_metrics.unresolved_orders=1;
    window.reply.orders[0].liability="SETTLEMENT_PENDING";
    journal.orders0.data[0].liability="SETTLEMENT_PENDING";
  }, input);
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  const button = name => page.getByRole("button", {name, exact: true});
  const rows = page.locator("button.order-line");
  await rows.first().waitFor();
  assert.equal(await page.locator(".personal-account-bar .account-recovery").count(), 0);
  assert.equal(await button("My orders").getAttribute("aria-pressed"), "true");
  const records=page.locator(".records-workspace");
  assert.equal(await records.count(),0);
  assert.equal(await button("Live trading records").count(),0);
  assert.equal(await rows.count(), 7);
  assert.equal(await rows.filter({hasText: "manual"}).count(), 1);
  assert.equal(await rows.filter({hasText: "Unassigned"}).count(), 2);
  await rows.filter({hasText: "SOLUSDT"}).click();
  assert.equal(await button("Review cancellation").count(), 0);
  await rows.filter({hasText: "manual"}).click();
  await button("Review cancellation").waitFor();
  assert.match(await page.locator(".order-detail").textContent(), /Original request · ticket/);
  console.log("PASS account feed keeps manual, strategy, external and independent unassigned rows");
  await button("View original contract · Momentum · Version 2").waitFor();
  await button("Filled").click();
  assert.equal(await rows.count(), 3);
  await button("All").click();
  assert.equal(await rows.count(), 7);
  assert.match(await button("View original contract · manual · Version 3").textContent(), /Strategy · Version 3/);
  await button("View original contract · Momentum · Version 1").click();
  const detail = page.locator(".order-contract-detail");
  await detail.getByText(/Historical contract/).waitFor();
  assert.equal(await button("My contracts").getAttribute("aria-pressed"), "true");
  assert.equal(await records.count(),0);
  assert.equal(await button("Live trading records").count(),0);
  assert.match(await detail.textContent(), /Contract version 1/);
  assert.doesNotMatch(await detail.textContent(), /original-2/);
  assert.equal(await button("Review cancellation").count(), 0);
  await detail.locator(":scope > details > summary").click();
  await detail.getByText("original-1", {exact: true}).waitFor();
  await detail.locator(":scope > details > summary").click();
  const calls = () => page.evaluate(() => window.calls.filter(([n,a])=>n==="manual_live_contract"&&a.request).map(([,a])=>a.request));
  const ledger=detail.locator(".contract-ledger");
  await ledger.locator(".order-line").click();
  await ledger.getByText("702", {exact:true}).waitFor();
  assert.match(await ledger.textContent(), /Orders with unresolved obligations · 1/);
  assert.match(await ledger.textContent(), /Settlement pending/);
  assert.doesNotMatch(await detail.textContent(), /BOOK_ONLY|999 unresolved/);
  assert.equal(await button("Review cancellation").count(), 0);
  assert.deepEqual(await calls(), [{id:"b".repeat(32), operation:"STATUS", order:"1".repeat(64)},
                                  {id:"b".repeat(32), operation:"HISTORY", section:"orders", offset:"0"}]);
  console.log("PASS original activated contract under My contracts despite newer receipt of same strategy");
  await button("Fills").click();
  await ledger.getByText("0.552 USDT", {exact:true}).waitFor();
  assert.match(await ledger.locator(".contract-fees").textContent(),/0\.92 USDT/);
  assert.equal(await ledger.getByText("Selected order", {exact:true}).count(), 2);
  assert.match(await detail.textContent(), /Selected order · filled · Settlement pending/);
  assert.match(await ledger.textContent(), /15:55:31.956/);
  assert.match(await ledger.textContent(), /16:55:31.956/);
  await ledger.locator("summary").last().click();
  assert.match(await ledger.locator("details[open]").textContent(), /702/);
  assert.doesNotMatch(await ledger.textContent(), /703/);
  await ledger.locator("summary").last().click();
  if (process.env.LEDGER_SCREEN) await detail.screenshot({path:process.env.LEDGER_SCREEN});
  await button("Decisions").click();
  await ledger.getByText(/Accepted and rejected decisions only/).waitFor();
  assert.equal(await ledger.locator("tbody tr").count(), 25);
  await button("Next").click();
  await ledger.getByText(/Page 2/).waitFor();
  assert.equal(await ledger.locator("tbody tr").count(), 1);
  await button("Previous").click();
  await ledger.getByText(/Page 1/).waitFor();
  await page.evaluate(()=>window.journal.decisions25.durable_digest="f".repeat(64));
  await button("Next").click();
  await ledger.getByRole("alert").waitFor();
  assert.equal(await ledger.locator("tbody tr").count(), 0);
  await button("Refresh history").click();
  await ledger.locator(".order-line").waitFor();
  await page.evaluate(() => window.journal.fills0.journal_stream="other");
  await button("Fills").click();
  await ledger.getByRole("alert").waitFor();
  assert.equal(await ledger.locator("tbody tr").count(), 0);
  await page.evaluate(() => window.journal.fills0.journal_stream="original-stream");
  await page.evaluate(() => {
    const current=journal.fills0;
    window.savedFees=structuredClone(current);
    const makeFill=i=>({...current.data[0],fill_digest:(i+1).toString(16).padStart(64,"0"),
      native_trade_id:String(i),fee_asset:i<25?"BTC":"USDT",fee:i<25?"0.00000001":"0.01"});
    current.total=26;
    current.execution_metrics.fills=26;
    journal.orders0.execution_metrics.fills=26;
    current.data=Array.from({length:25},(_,i)=>makeFill(i));
    current.next_offset=25;
    journal.fills25={...current,offset:25,data:[makeFill(25)],next_offset:null};
  });
  await button("Refresh history").click();
  await ledger.locator(".order-line").waitFor();
  await button("Fills").click();
  const feesButton=button("Calculate fees across all fills");
  await feesButton.waitFor();
  assert.ok(!(await calls()).some(r=>r.section==="fills"&&r.offset==="25"));
  await feesButton.click();
  const totals=ledger.locator(".contract-fees strong");
  await totals.first().waitFor();
  assert.deepEqual(await totals.allTextContents(),["0.00000025 BTC","0.01 USDT"]);
  await button("Orders").click();
  await ledger.locator(".order-line").waitFor();
  await page.evaluate(()=>window.journal.fills25.contract_id="original-2");
  await button("Fills").click();
  await feesButton.click();
  await ledger.getByText(/Could not verify all fill fees/).waitFor();
  assert.equal(await totals.count(),0);
  await page.evaluate(()=>window.journal.fills0=window.savedFees);
  console.log("PASS terminal unresolved order, no book balances, on-demand 26-fill fees and rejected successor page");
  assert.ok((await calls()).every(r=>r.id==="b".repeat(32)&&["STATUS","HISTORY"].includes(r.operation)));
  console.log("PASS orders, original late fill, decisions, next, previous, changed journal and read-only refresh");
  await button("← My orders").click();
  await rows.first().waitFor();
  await page.evaluate(() => {
    const {activitySnapshot:read, orderReceipt:match, orderStatusMatches:valid}=helpers;
    const verify=(ok,why)=>{if(!ok)throw Error(why)};
    const [s,m]=activity.orders, [r]=activity.requests, readRows=(orders,requests=[r])=>
      read({...activity,orders,requests},"demo").orders;
    const bound=readRows([s],[])[0]._target;
    const first=journal.orders0;
    const cursor={section:"orders",offset:0};
    for(const bad of [{id:"other"},{account:"other"},{contract_id:"original-2"},{strategy_id:"other"},
         {allocation_id:"other"},{order_scope:"LIVE_STRATEGY"},{coverage:null},{source:"status"},
         {section:"fills"},{offset:25},{total:0},{next_offset:1},{durable_prefix:0},{durable_digest:null},
         {order_binding:{...first.order_binding,generation:2}},{order_binding:{...first.order_binding,lane_id:"other"}},
         {data:[{...first.data[0],strategy:"other"}]},{data:[{...first.data[0],id:"2".repeat(64)}]}]){
      let ok=false;
      try{helpers.contractPage({...first,...bad},bound,reply.id,cursor);}catch{ok=true;}
      verify(ok,"foreign or unverified history "+JSON.stringify(bad));
    }
    for(const bad of [{account:"other"},{strategy:"other"},{generation:2},{contract:"original-2"},
        {lane:"other"},{grantGeneration:1},{grant:"other"},{allocation:"other"}]){
      const wrong={...bound,...bad};
      verify(!match(wrong,receipts),"wrong receipt "+JSON.stringify(bad));
    }
    const original=match(bound,receipts);
    verify(!match(bound,[original,original]),"ambiguous receipt");
    for(const bad of [{account:"other"},{strategy:"other"},{restored:false},{contract:"original-2"},
        {order_scope:"ACTIVE_AND_SELECTED",capital_stop_generation:2},{orders:[m]},{orders:[s,s]}]){
      verify(!valid(bound,original.id,{...reply,...bad}),"wrong status");
    }
    verify(valid(bound,original.id,{...reply,order_scope:"ACTIVE_AND_SELECTED",capital_stop_generation:1}),"active");
    verify(readRows([m])[0].cancelable,"verified request");
    for(const [orders,requests] of [[[m,m],[r]],[[m],[]],[[m],[r,r]],[[m],[{...r,order_id:"other"}]],
        [[m],[r,{...r,request_id:"second"}]],[[m],[{...r,state:"WAITING"}]],
        [[m],[{...r,order_id:null}]],[[m],[{...r,available_actions:[]}]],[[{...m,_strategy_id:"other"}],[r]],
        [[{...m,origin:"EXTERNAL"}],[r]],[[{...m,_request_id:null}],[r]],[[m],[{...r,state:"UNKNOWN"}]]]){
      verify(!readRows(orders,requests).some(o=>o.cancelable),"unverified cancellation");
    }
    verify(readRows([s,s],[]).length===1&&!readRows([s,s],[])[0]._target,"duplicate order");
    verify(!readRows([{...s,_capital_owner:null}],[])[0]._target,"legacy missing proof");
    verify(!readRows([{...s,_capital_owner:{...s._capital_owner,strategy_id:"other"}}],[])[0]._target,"conflict");
    verify(read(activity,"second").orders.length===0,"other account");
    verify(read(activity,"demo",activity).orders.length===7,"same cursor");
    for(const bad of [{revision:"different"},{scope:{...activity.scope,writer_instance_id:"other"}},
        {scope:{...activity.scope,lane_id:"other"}},{scope:{...activity.scope,account:"other"}}]){
      verify(read({...activity,...bad},"demo",activity).changed,"stale cursor");
    }
  });
  console.log("PASS request proof, deduplication, account, lane, revision, writer, grant, contract and generation checks");
  await page.evaluate(() => {
    Object.assign(journal.orders0.data[0], {state:"ACKED", cancelable:true,revision:"ignored",liability:"BOOK_SETTLEMENT_DUE"});
    journal.orders0.execution_metrics.unresolved_orders=0;
    journal.orders0.execution_metrics.fills=2;
    journal.fills0.execution_metrics.unresolved_orders=0;
    show("zh");
  });
  await rows.filter({hasText:"未归属"}).first().waitFor();
  assert.equal(await rows.filter({hasText:"manual"}).count(), 1);
  assert.equal(await rows.filter({hasText:"未归属"}).count(), 2);
  if (process.env.ORDER_SCREEN) {
    await page.locator(".live-account-orders").screenshot({path:process.env.ORDER_SCREEN});
  }
  await button("查看原合同 · Momentum · 版本 1").click();
  await ledger.locator(".order-line").click();
  assert.equal(await button("核对并撤单").count(), 0);
  assert.match(await ledger.textContent(), /分账有欠款，无法归属到本合同/);
  assert.match(await ledger.textContent(), /未结订单 · 0/);
  await button("成交").click();
  await ledger.getByText("0.552 USDT", {exact:true}).waitFor();
  assert.match(await ledger.locator(".contract-fees").textContent(),/成交手续费合计0\.92 USDT/);
  if (process.env.LEDGER_ZH_SCREEN) await detail.screenshot({path:process.env.LEDGER_ZH_SCREEN});
  await button("← 我的订单").click();
  await rows.first().waitFor();
  const countAfterHistory=(await calls()).length;
  await page.evaluate(() => receipts.push(receipts.find(r=>r.id===reply.id)));
  await button("查看原合同 · Momentum · 版本 1").click();
  await detail.getByText(/仅显示下单时的归属/).waitFor();
  assert.equal((await calls()).length, countAfterHistory);
  await page.locator(".personal-account-bar select").selectOption("second");
  await detail.waitFor({state:"detached"});
  assert.equal(await page.locator(".personal-account-bar .account-recovery").count(), 0);
  await button("我的订单").click();
  await page.locator(".live-account-orders").getByText(/订单列表不完整，可能还有其他挂单/).waitFor();
  assert.equal(await rows.count(), 0);
  assert.equal((await calls()).length, countAfterHistory);
  assert.equal(await page.evaluate(() => window.unexpected), undefined);
  assert.deepEqual(errors, []);
  console.log("PASS Chinese manual label, ambiguous receipt read-only fallback, account switch and unavailable index");

  assert.equal(await records.count(),0);
  assert.equal(await page.evaluate(() => window.calls.some(([name])=>name==="lanes_list")),false);
  await page.evaluate(() => {
    window.liveLane={lane_id:"desk",mode:"LIVE",account:"demo",principal:"synthetic",generation:1,
      strategies:["desk-tickets"],venue:"local",product:"SPOT",instrument:"USD",files:[],read_only:true};
    window.manualBook=true;
  });
  await button("我的合同").click();
  await button("实盘记录").waitFor();
  assert.equal(await records.count(),0);
  assert.equal(await page.locator(".live-account-orders").count(),0);
  await button("实盘记录").click();
  await records.getByText(/当前账户没有可查看的实盘记录/).waitFor();
  assert.equal(await button("我的合同").getAttribute("aria-pressed"),"true");
  assert.equal(await page.evaluate(()=>window.calls.some(([name])=>name==="lanes_live_records")),false);
  const accountSelector=page.locator(".personal-account-bar select");
  await accountSelector.selectOption("demo");
  await records.locator(".kpi-grid").getByText("357 USD", {exact:true}).waitFor();
  assert.match(await records.locator(".trading-main h2").first().textContent(),/手动分账/);
  assert.equal(await records.getByRole("tab").count(),4);
  assert.equal(await records.locator(".strategy-chips").count(),0);
  await accountSelector.selectOption("second");
  await records.getByText(/当前账户没有可查看的实盘记录/).waitFor();
  assert.doesNotMatch(await records.textContent(),/357 USD|desk-tickets/);
  await button("← 我的合同").click();
  await button("实盘记录").waitFor();
  await button("我的订单").click();
  await page.locator(".live-account-orders").waitFor();
  assert.equal(await records.count(),0);
  assert.equal(await page.evaluate(() => window.unexpected), undefined);
  assert.deepEqual(errors, []);
  console.log("PASS contracts-only records, no reads in account orders, manual book and account switch");
  await page.evaluate(() => { window.calls.length=0; window.manualBook=false; window.showRecords(); });
  const grid = page.locator(".records-workspace .kpi-grid");
  await grid.getByText("357 USD", {exact:true}).waitFor();
  assert.equal(await records.getByRole("tab").count(),5);
  assert.equal(await records.getByText("Select a saved run",{exact:true}).count(),0);
  assert.equal(await records.locator(".strategy-chips").count(),0);
  assert.match(await records.locator(".trading-main h2").first().textContent(),/verified-owner/);
  assert.equal(await grid.getByText("0.00000002 USD",{exact:true}).count(),1);
  assert.equal(await grid.getByText("3.99999998 USD",{exact:true}).count(),1);
  assert.equal(await page.locator(".performance-key").getByText("0.00000002 USD",{exact:true}).count(),1);
  await page.getByRole("tab", {name:"Fills",exact:true}).click();
  await page.getByText("demo-fill-0", {exact:true}).waitFor();
  await button("Next page").click();
  await page.getByText("demo-fill-25", {exact:true}).waitFor();
  await page.evaluate(() => window.changeLaneAccount());
  await page.getByText("second-fill-0", {exact:true}).waitFor();
  assert.match(await grid.textContent(),/469 USD/);
  assert.equal(await grid.getByText("2 USD · 0.02 BNB",{exact:true}).count(),1);
  assert.equal(await grid.getByText("Pending fees 0.001 USD",{exact:true}).count(),1);
  assert.equal(await page.getByText("Partial P&L · Fills awaiting settlement",{exact:true}).count(),1);
  assert.doesNotMatch(await page.locator(".records-workspace").textContent(),/357 USD|demo-fill-/);
  for (const [failure,code] of [["transport","BRIDGE_UNAVAILABLE"],["identity","HISTORY_REPLY_IDENTITY_MISMATCH"],
                               ["unavailable","HISTORY_QUERY_TIMEOUT"]]) {
    await page.evaluate(value => { window.liveFailure=value; }, failure);
    await button("Refresh").click();
    await page.locator(".warn-block").getByText(new RegExp(code)).waitFor();
    assert.doesNotMatch(await page.locator(".records-workspace").textContent(),/469 USD|second-fill-/);
  }
  await page.evaluate(() => { window.liveFailure=null; });
  await button("Refresh").click();
  await page.getByText("second-fill-0", {exact:true}).waitFor();
  const reads=await page.evaluate(() => window.calls.filter(([name])=>name==="lanes_live_records").map(([,args])=>args));
  assert.deepEqual(reads, [["performance",0],["fills",0],["fills",25],...Array(5).fill(["fills",0])]
    .map(([section,offset])=>({laneId:"same-lane",section,offset})));
  assert.equal(await page.evaluate(() => window.unexpected), undefined);
  assert.deepEqual(errors, []);
  console.log("PASS single LIVE records read, paging, same-lane account switch, failed refresh and recovery");

  await page.evaluate(() => { window.calls.length=0; window.showRecords("PAPER"); });
  const warning=page.getByText(/The previous resume could not be confirmed/);
  await warning.waitFor();
  await page.getByText("Check recovery",{exact:true}).click();
  await page.getByText(/Match the original order IDs/).waitFor();
  await page.locator(".strategy-chips").getByRole("button",{name:"sibling"}).click();
  await page.getByText("How to restart",{exact:true}).waitFor();
  assert.equal(await warning.count(),0);
  assert.equal(await page.evaluate(() => window.calls.some(([name])=>name.startsWith("paper_"))),false);
  assert.deepEqual(errors,[]);
  console.log("PASS interrupted PAPER resume is visible only on the affected strategy and issues no command");

  const held=page.getByText(/This book has 101 USDT reserved/);
  await page.evaluate(() => { window.reconciling="pending"; });
  await button("Refresh").click();
  await page.getByText(/ledger is awaiting confirmation/).waitFor();
  assert.equal(await held.count(),0);
  await page.evaluate(() => { window.reconciling="durable"; });
  await button("Refresh").click();
  await held.waitFor();
  assert.match(await held.innerText(), /1 pending order\./);
  await page.locator(".strategy-chips").getByRole("button",{name:"sample"}).click();
  await page.getByText(/account is being reconciled.*previous resume could not be confirmed/).waitFor();
  assert.equal(await held.count(),0);
  await page.evaluate(() => { window.reconciling=null; });
  await button("Refresh").click();
  await page.getByText(/account is being reconciled/).waitFor({state:"detached"});
  await warning.waitFor();
  assert.equal(await page.evaluate(() => window.calls.some(([name])=>name.startsWith("paper_"))),false);
  assert.deepEqual(errors,[]);
  console.log("PASS PAPER reserve shown only for its book and durable head, cleared after reconciliation");
} finally {
  await browser.close();
}
