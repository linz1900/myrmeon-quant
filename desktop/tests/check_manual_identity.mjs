// Offline renderer. No Tauri process, external account, credentials or exchange.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const entry = `
import {createRoot} from "react-dom/client";
import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
import {ManualLive} from "./src/pages/lane/ManualLive";
import {selectPersonalAccount} from "./src/personalAccounts";
const account = {
  account_id:"demo", alias:"demo", venue:"binance", product:"SPOT", environment:"LIVE_CONTROLLED",
  credential_revision:1, service_status:"available", allowed_actions:[],
  service_control:{recovery_basis:"ORDER_RESERVES_RETAINED", personal_review_ready:true,
    account_sync_ready:true, send_control:"AUTHORIZED", stopped:false, gateway_stopped:false,
    economic_restore_complete:false, order_isolation:{held_count:1, history_status:"CONFLICT",
      history_shared_conflict:false, last_result:"RESERVES_RETAINED", scope:"POSITION",
      last_failure:"HISTORY_POSITION_CONFLICT"}},
  ticket_defaults:{venue:"binance",product:"SPOT",base:"BTC",quote:"USDT",instrument:"BTCUSDT",
    capital:"1000",max_order:"800",max_position_notional:"1000",fee_upper_bps:10,sources:{},claims:[],
    min_order_notional:"1",max_open_orders:4,max_in_flight_notional:"400",price_band_bps:0}
};
window.reviews=[];
window.intents=[];
window.origins=[];
window.reads=[];
window.rows=[{id:"old",state:"UNKNOWN",instrument:"BTCUSDT",_strategy_id:"A",filled_qty:"0",qty:"1",reserved_cash:"1"}];
window.requests=[];
window.unexpected=[];
window.proposal = {schema:"myrmeon-manual-contract/1",account:"demo",execution:{
    venue:"binance", product:"SPOT", instrument:"BTCUSDT",base:"BTC",quote:"USDT"},
  limits:{inherit_account_limits:true,fee_upper_bps:10},validity:{expires_at:"2040-01-01T00:00:00Z"},
  single_execution:{id:"proposal-once",order:{side:"BUY",quantity:"1",price:"100",order_type:"LIMIT",time_in_force:"GTC"}}};
window.__TAURI_INTERNALS__ = {invoke:async(name, args)=>{
  if(name==="personal_accounts")return {accounts:window.emptyAccount?[]:[window.activation?{...account,ticket_defaults:undefined}:account]};
  if(name==="manual_live_review"){
    intents.push(args.intent);
    origins.push(args.proposalId ?? null);
    const n=reviews.push(args.intent.single_execution);
    return {id:String(n).repeat(32),review_sha256:"a".repeat(64),summary:"review-"+n,
      account_only:!!window.activation,status:"REVIEW_REQUIRED"};
  }
  if(name==="manual_live_confirm")return new Promise((resolve,reject)=>requests.push({args,resolve,reject}));
  if(name==="contract_inbox")return args.operation==="list"?[{id:"c".repeat(64),received:1800000000}]:{contract:proposal,principal:"fixture"};
  if(name==="manual_live_contract"){if(args.request?.operation==="STATUS")unexpected.push(name);return [];}
  if(name==="personal_activity"){
    reads.push(args);
    const page={account:"demo",pending_only:args.pendingOnly,revision:String(reads.length),
      scope:{account:"demo",lane_id:"lane",writer_instance_id:"writer"},complete:true,
      orders:rows,requests:[],unverified:[]};
    if(window.holdPending && args.pendingOnly) {
      window.holdPending=false;
      return new Promise(resolve=>{window.finishOldRead=()=>resolve(page)});
    }
    return page;
  }
  unexpected.push(name);
  throw Error(name);
}};
selectPersonalAccount("demo");
window.cache=new QueryClient();
createRoot(document.querySelector("#root")).render(<QueryClientProvider client={cache}>
  <ManualLive language="en" initialPage="order"/>
</QueryClientProvider>);
`;
const bundle = esbuild.buildSync({
  stdin: {contents:entry, loader:"tsx", resolveDir:process.cwd()},
  loader:{".png":"empty",".svg":"empty",".css":"empty"}, write:false, bundle:true,
  jsx:"automatic", define:{"process.env.NODE_ENV":'"production"'}
});
const browser = await chromium.launch({headless:true, executablePath:process.env.CHROMIUM_PATH,
  args:["--disable-background-networking","--disable-component-update","--disable-sync","--host-resolver-rules=MAP * ~NOTFOUND"]});
const page = await browser.newPage({offline:true});
try {
  const errors=[];
  page.on("pageerror", e=>{errors.push(String(e));console.error(e)});
  page.setDefaultTimeout(4000);
  await page.route("**/*", route=>route.request().isNavigationRequest()
    ? route.fulfill({contentType:"text/html",body:'<div id="root"></div>'}) : route.abort());
  await page.goto("https://fixture.invalid/");
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  const button = name => page.getByRole("button",{name,exact:true});
  const prepare=async()=>{
    await page.getByText("BTC / USDT",{exact:true}).first().waitFor();
    await page.getByLabel("Limit price",{exact:true}).fill("100");
    await page.getByLabel("Quantity",{exact:true}).fill("1");
    await button("Confirm and submit").waitFor();
  };
  const doubleConfirm=async()=>{
    await button("Confirm and submit").evaluate(b=>{b.click();b.click()});
    await page.getByText("Waiting for the service receipt…").waitFor();
  };
  await button("My orders").click();
  await button("Unknown").click();
  await button("Delete").click();
  await button("Confirm deletion").click();
  await page.getByText("No unresolved reviews on this account.").waitFor();
  await button("All").click();
  await page.locator(".order-line").first().waitFor();
  await button("Order").click();
  await button("My orders").click();
  await button("Unknown").click();
  await page.getByText("No unresolved reviews on this account.").waitFor();
  assert.equal(await page.evaluate(()=>requests.length),0);
  console.log("PASS local task deletion survives remount and preserves the order");
  await button("Order").click();
  await prepare();
  assert.equal(await page.locator(".order-recovery").count(),0);
  assert.equal(await page.evaluate(()=>requests.length),0);
  await doubleConfirm();
  assert.equal(await page.evaluate(()=>requests.length),1);
  console.log("PASS position-only conflict, current order reaches mock confirmation once");
  await button("New draft").click();
  await page.getByText("1".repeat(32),{exact:true}).waitFor();
  assert.equal(await page.getByLabel("Quantity",{exact:true}).inputValue(),"");
  await prepare();
  assert.equal(await page.evaluate(()=>requests.length),1);
  await doubleConfirm();
  const [a,b]=await page.evaluate(()=>reviews);
  assert.deepEqual(a.order,b.order);
  assert.ok(a.id && b.id && a.id!==b.id);
  assert.deepEqual(await page.evaluate(()=>requests.map(r=>r.args.id)),["1".repeat(32),"2".repeat(32)]);
  await page.evaluate(async()=>{
    requests[0].resolve({status:"PERSONAL_ORDER_RECEIVED",execution_id:reviews[0].id});
    await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
  });
  await page.getByText("2".repeat(32),{exact:true}).waitFor({state:"attached"});
  assert.equal(await page.locator(".personal-account-bar select").isDisabled(),true);
  assert.equal(await button("New order on this account").count(),0);
  await page.evaluate(()=>requests[1].reject(Error("Reply lost")));
  await page.getByText(/Check the original receipt/).waitFor();
  assert.equal(await button("Confirm and submit").count(),0);
  assert.equal(await page.evaluate(()=>requests.length),2);
  await button("New draft").click();
  await prepare();
  await doubleConfirm();
  await button("New draft").click();
  await prepare();
  await page.getByText("review-4",{exact:true}).waitFor();
  await page.evaluate(async()=>{
    requests[2].reject(Error("PREFLIGHT_NOT_SUBMITTED"));
    await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
  });
  assert.equal(await button("Confirm and submit").isEnabled(),true);
  assert.equal(await page.getByText("review-4",{exact:true}).count(),1);
  assert.equal(await page.getByText(/Not submitted. Edit this draft/).count(),0);
  assert.equal(await page.evaluate(()=>requests.length),3);
  await button("Edit").click();
  await page.evaluate(()=>{window.activation=true});
  await button("Review order").click();
  await button("Enable account").click();
  assert.equal(await button("New draft").isDisabled(),true);
  await page.reload();
  await page.evaluate(()=>{window.activation=true});
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  await page.locator(".personal-account-bar select").getByText(/Controlled live/).waitFor({state:"attached"});
  const fill = (name,value)=>page.getByLabel(name,{exact:true}).fill(value);
  await fill("Base asset","BTC");
  await fill("Quote asset","USDT");
  await fill("Limit price","100");
  await fill("Quantity","1");
  await fill("Ticket budget","1000");
  await fill("Ticket cap","500");
  await fill("Position cap","1000");
  await page.getByText("Optional limits for first activation",{exact:true}).click();
  await fill("Local minimum","1");
  await fill("Open order limit","4");
  await fill("In-flight cap","400");
  await fill("Price band (bps, off by default)","0");
  await button("Review order").click();
  await button("Enable account").click();
  await page.evaluate(()=>{
    window.activation=false;
    requests[0].resolve({status:"PERSONAL_ACCOUNT_ENABLED"});
  });
  await button("Confirm and submit").waitFor();
  const [opening,preview]=await page.evaluate(()=>intents);
  assert.deepEqual(opening.limits.ticket_settings,
    {min_order_notional:"1",max_open_orders:4,max_in_flight_notional:"400",price_band_bps:0});
  assert.deepEqual(preview.single_execution,opening.single_execution);
  assert.deepEqual(preview.limits,{inherit_account_limits:true,fee_upper_bps:10,max_order:"500"});
  assert.equal(await page.getByLabel("Ticket cap",{exact:true}).inputValue(),"500");
  assert.equal(await page.evaluate(()=>requests.length),1);
  await button("Edit").click();
  await fill("Quantity","2");
  await button("Review order").click();
  await doubleConfirm();
  await page.evaluate(()=>{
    cache.setQueryData(["local-pending","demo","earlier"],"old");
    cache.setQueryData(["personal-activity","other"],"unchanged");
    requests[1].resolve({status:"PERSONAL_ORDER_RECEIVED",execution_id:reviews[2].id});
  });
  await button("New order on this account").click();
  assert.equal(await page.evaluate(()=>cache.getQueryData(["local-pending","demo","earlier"])),undefined);
  assert.equal(await page.evaluate(()=>cache.getQueryData(["personal-activity","other"])),"unchanged");
  await prepare();
  const [edit,second]=await page.evaluate(()=>intents.slice(2));
  assert.equal(edit.single_execution.order.quantity,"2");
  assert.equal(edit.single_execution.id,opening.single_execution.id);
  assert.notEqual(second.single_execution.id,opening.single_execution.id);
  assert.deepEqual(edit.limits,preview.limits);
  assert.deepEqual(second.limits,{inherit_account_limits:true,fee_upper_bps:10});
  assert.equal(await page.getByLabel("Ticket cap",{exact:true}).count(),0);
  assert.equal(await page.evaluate(()=>requests.length),2);
  console.log("PASS first activation with all optional limits, inherited preview, edit and new ticket");
  await page.reload();
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  await page.evaluate(()=>{window.rows=[]});
  await button("My orders").click();
  await page.getByText("No orders yet.",{exact:true}).waitFor();
  await button("Agent proposals").click();
  await button("Open draft").click();
  await button("Confirm and submit").waitFor();
  assert.equal(await page.evaluate(()=>requests.length),0);
  await doubleConfirm();
  await page.evaluate(()=>{
    window.rows=[{id:"proposal-once",instrument:"proposal-result",state:"UNKNOWN",filled_qty:"0",qty:"1",reserved_cash:"1"}];
    requests[0].resolve({status:"PERSONAL_ORDER_RECEIVED",execution_id:"proposal-once"});
  });
  await page.getByRole("status").filter({hasText:/Submitted. Check progress in My orders or My contracts/}).waitFor();
  assert.equal(await page.locator(".strategy-draft-grid:visible").isVisible(),true);
  assert.equal(await page.evaluate(()=>requests.length),1);
  assert.equal(await page.evaluate(()=>reviews[0].id),"proposal-once");
  assert.deepEqual(await page.evaluate(()=>origins),["c".repeat(64)]);
  assert.equal(await button("View my orders").count(),0);
  await button("My orders").click();
  await page.getByText("Account orders",{exact:true}).waitFor();
  await page.getByText("proposal-result",{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>reads.length),2);
  console.log("PASS proposal submitted once, replaced cached empty orders without redirect or polling");
  await button("Import Strategy").click();
  await page.getByText("Paste contract JSON",{exact:true}).click();
  await page.getByRole("textbox",{name:"Contract JSON",exact:true}).fill(await page.evaluate(()=>{
    const doc=structuredClone(proposal);
    doc.single_execution.id="import-once";
    return JSON.stringify(doc);
  }));
  await button("Review order").click();
  await doubleConfirm();
  await page.evaluate(()=>{window.holdPending=true;window.rows=[]});
  await button("My orders").click();
  await button("Unknown").click();
  await page.waitForFunction(()=>!!window.finishOldRead);
  await page.evaluate(()=>{
    window.rows=[{id:"import-once",instrument:"import-result",state:"UNKNOWN",filled_qty:"0",qty:"1",reserved_cash:"1"}];
    requests[1].reject(Error("Reply lost"));
  });
  await page.getByText("import-result",{exact:true}).waitFor();
  await page.evaluate(async()=>{
    finishOldRead();
    await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
  });
  assert.equal(await page.getByText("import-result",{exact:true}).isVisible(),true);
  await button("All").click();
  await page.getByText("import-result",{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>reads.filter(r=>r.pendingOnly).length),2);
  assert.equal(await page.evaluate(()=>reads.every(r=>r.account==="demo")),true);
  assert.equal(await page.evaluate(()=>requests.length),2);
  assert.deepEqual(await page.evaluate(()=>origins),["c".repeat(64), null]);
  console.log("PASS import with lost reply updates pending and all orders, ignores older in-flight read");
  assert.deepEqual(await page.evaluate(()=>unexpected),[]);
  await page.goto("https://fixture.invalid/empty");
  await page.evaluate(() => { window.emptyAccount=true; });
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  await page.getByRole("link",{name:"Open account settings"}).click();
  assert.equal(new URL(page.url()).hash,"#/settings/accounts");
  assert.equal(await page.evaluate(()=>requests.length+reviews.length),0);
  console.log("PASS empty account link without review or submission");
  assert.deepEqual(errors,[]);
  console.log("PASS double confirmation, independent same terms, delayed receipt, lost reply, activation guard");
} catch(error) {
  console.error((await page.locator("body").innerText()).slice(-1300));
  throw error;
} finally {
  await browser.close();
}
