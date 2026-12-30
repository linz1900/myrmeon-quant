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
    capital:"1000",max_order:"500",max_position_notional:"1000",fee_upper_bps:10,sources:{},claims:[]}
};
window.reviews=[];
window.requests=[];
window.unexpected=[];
window.proposal = {schema:"myrmeon-manual-contract/1",account:"demo",execution:{
    venue:"binance", product:"SPOT", instrument:"BTCUSDT",base:"BTC",quote:"USDT"},
  limits:{inherit_account_limits:true,fee_upper_bps:10},validity:{expires_at:"2040-01-01T00:00:00Z"},
  single_execution:{id:"proposal-once",order:{side:"BUY",quantity:"1",price:"100",order_type:"LIMIT",time_in_force:"GTC"}}};
window.__TAURI_INTERNALS__ = {invoke:async(name, args)=>{
  if(name==="personal_accounts")return {accounts:[account]};
  if(name==="manual_live_review"){
    const n=reviews.push(args.intent.single_execution);
    return {id:String(n).repeat(32),review_sha256:"a".repeat(64),summary:"review-"+n,
      account_only:!!window.activation,status:"REVIEW_REQUIRED"};
  }
  if(name==="manual_live_confirm")return new Promise((resolve,reject)=>requests.push({args,resolve,reject}));
  if(name==="contract_inbox")return args.operation==="list"?[{id:"c".repeat(32),received:1800000000}]:{contract:proposal,principal:"fixture"};
  if(name==="manual_live_contract"){if(args.request?.operation==="STATUS")unexpected.push(name);return [];}
  if(name==="personal_activity")return {account:"demo",complete:true,orders:[{id:"old",state:"UNKNOWN",instrument:"BTCUSDT",_strategy_id:"A",filled_qty:"0",qty:"1",reserved_cash:"1"}],requests:[],unverified:[]};
  unexpected.push(name);
  throw Error(name);
}};
selectPersonalAccount("demo");
createRoot(document.querySelector("#root")).render(<QueryClientProvider client={new QueryClient()}>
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
  await page.getByText("No unresolved reviews on this page.").waitFor();
  await button("All").click();
  await page.locator(".order-line").first().waitFor();
  await button("Order").click();
  await button("My orders").click();
  await button("Unknown").click();
  await page.getByText("No unresolved reviews on this page.").waitFor();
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
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  await button("Agent proposals").click();
  await button("Open draft").click();
  await button("Confirm and submit").waitFor();
  assert.equal(await page.evaluate(()=>requests.length),0);
  await doubleConfirm();
  await page.evaluate(()=>requests[0].resolve({status:"PERSONAL_ORDER_RECEIVED",execution_id:"proposal-once"}));
  await page.getByRole("status").filter({hasText:/Submitted. Check progress in My orders or My contracts/}).waitFor();
  assert.equal(await page.locator(".strategy-draft-grid:visible").isVisible(),true);
  assert.equal(await page.evaluate(()=>requests.length),1);
  assert.equal(await page.evaluate(()=>reviews[0].id),"proposal-once");
  assert.equal(await button("View my orders").count(),0);
  await button("My orders").click();
  await page.getByText("Account orders",{exact:true}).waitFor();
  console.log("PASS proposal auto-prepared, submitted once, inline result without redirect or status polling");
  assert.deepEqual(await page.evaluate(()=>unexpected),[]);
  assert.deepEqual(errors,[]);
  console.log("PASS double confirmation, independent same terms, delayed receipt, lost reply, activation guard");
} catch(error) {
  console.error((await page.locator("body").innerText()).slice(-1300));
  throw error;
} finally {
  await browser.close();
}
