// Offline React and localStorage exercise. Only synthetic account projections.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const entry = `
import {createRoot} from "react-dom/client";
import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
import {AccountActivity} from "./src/pages/lane/OrderActivity";
import {RecoveryLink} from "./src/pages/lane/ReviewInbox";

const root = createRoot(document.querySelector("#root"));
const order = n => ({id:n.toString(16).padStart(64,"0"),state:"UNKNOWN",instrument:"asset-"+n,
  _strategy_id:"Trend",_capital_owner:{strategy_id:"Trend",contract_id:"original",generation:2,
    allocation_id:"book",grant_id:"grant",grant_generation:1,execution_id:null},
  created_ns:String(n),filled_qty:"0",reserved_cash:"5",qty:"1",price:"5"});
window.calls=[];
window.revision=1;
window.rows=[...Array.from({length:25},(_,i)=>({...order(i+1),state:"FILLED"})),order(26)];
window.__TAURI_INTERNALS__={invoke:async(name,args)=>{
  if(name!=="personal_activity") throw Error("Unexpected command: "+name);
  calls.push(args);
  const {account,pendingOnly,cursor,limit}=args;
  const scope={account,writer_instance_id:"writer",lane_id:"lane"};
  const result={account,pending_only:pendingOnly,scope,requests:[],unverified:[],orders:[],complete:false};
  if(account==="manual" && pendingOnly) {
    if(window.invalid) return {...result,revision:"3",pending_only:false,complete:true};
    if(!cursor) return {...result,revision:"3",reason:"MORE_REQUESTS",next_cursor:"scan"};
    return {...result,revision:"3",reason:"SOME_REQUESTS_NEED_REVIEW",unverified:["ticket"],
      requests:[{request_id:"ticket",state:"UNKNOWN",order_id:"manual-order",phase:"RECONCILIATION"}],
      orders:[{id:"manual-order",_request_id:"ticket",instrument:"manual-asset",state:"SENT",cancelable:true}]};
  }
  if(cursor && window.arrival) {
    window.arrival=false;
    window.rows.unshift(order(99));
    window.revision++;
    return {...result,revision:String(window.revision),reason:"REVISION_CHANGED"};
  }
  const data=pendingOnly?window.rows.filter(o=>o.state==="UNKNOWN"):window.rows;
  const start=Number(cursor??0);
  const more=data.length>start+limit;
  return {...result,revision:String(window.revision),orders:data.slice(start,start+limit),
    complete:!more,reason:more?"MORE_REQUESTS":null,next_cursor:more?String(start+limit):null};
}};
let index=0;
window.show=(account,inbox=false)=>{
  const status={account_id:account,environment:"LIVE_CONTROLLED",product:"SPOT",venue:"binance",
    credential_revision:1,service_control:{order_isolation:{held_count:0},order_review:{unknown_count:1}}};
  if(inbox) window.location.hash="#/orders/pending";
  root.render(<QueryClientProvider key={++index} client={new QueryClient()}>
    {inbox?<AccountActivity account={account} language="en" status={status} scope={["spot"]}
      onContract={target=>{window.target=target}}/>:
    <RecoveryLink status={status} language="en" open={()=>show(account,true)}/>}
  </QueryClientProvider>);
};
window.many=()=>{
  window.rows=Array.from({length:26},(_,i)=>order(i+1));
  window.arrival=true;
  show("third",true);
};
show("first");
`;
const bundle = esbuild.buildSync({stdin:{contents:entry,loader:"tsx",resolveDir:process.cwd()},
  write:false,bundle:true,jsx:"automatic",define:{"process.env.NODE_ENV":'"production"'}});
const browser = await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_PATH,
  args:["--disable-background-networking","--disable-component-update","--disable-sync","--host-resolver-rules=MAP * ~NOTFOUND"]});
const page = await browser.newPage({offline:true});
try {
  const errors=[];
  page.on("pageerror",e=>errors.push(String(e)));
  page.setDefaultTimeout(5000);
  await page.route("**/*",r=>r.request().isNavigationRequest()
    ? r.fulfill({contentType:"text/html",body:'<div id="root"></div>'}) : r.abort());
  await page.goto("https://fixture.invalid/");
  const mount=()=>page.addScriptTag({content:bundle.outputFiles[0].text});
  const button=name=>page.getByRole("button",{name,exact:true});
  const orders=page.locator(".order-line");
  await mount();
  await button("Review orders").click();
  await page.getByText("asset-26",{exact:true}).waitFor();
  assert.equal(await orders.count(),1);
  await button("View original contract · Trend · Version 2").click();
  assert.equal(await page.evaluate(()=>target.contract),"original");
  assert.ok(await page.evaluate(()=>calls.every(c=>c.pendingOnly&&c.account==="first")));
  await page.reload();
  await mount();
  await page.waitForFunction(()=>calls.length===1);
  await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
  assert.equal(await button("Review orders").count(),0);
  await page.evaluate(()=>show("first",true));
  await button("Delete").click();
  await button("Confirm deletion").click();
  await page.getByText("No unresolved reviews on this account.").waitFor();
  await button("All").click();
  await button("Next").click();
  await page.getByText("asset-26",{exact:true}).waitFor();
  assert.equal(await orders.count(),1);
  await page.evaluate(()=>show("first",true));
  await page.getByText("No unresolved reviews on this account.").waitFor();
  await page.evaluate(()=>show("second"));
  await button("Review orders").click();
  await page.getByText("asset-26",{exact:true}).waitFor();
  console.log("PASS position 26, original contract, one reminder across reload, dismissal and independent account");
  // Seed the old key exactly as shipped. The first matching snapshot preserves
  // dismissal even though v1 had no stored fee, liability or cancel baseline.
  await page.evaluate(async()=>{
    const row=window.rows[25];
    delete row.filled_qty;
    Object.assign(row,{filled:"1",fees:"0.1",reserved_qty:"0",reserved_fee:"0.2",released:"0",
      liability:"SETTLEMENT_PENDING",cancel_state:null,writer_started:true,handed_off:true,
      fills:[{native_trade_id:"2",fee:"0.1",fee_asset:"BNB"},{native_trade_id:"1",fee:"0",fee_asset:"BNB"}]});
    const scope=JSON.stringify(["legacy","LIVE_CONTROLLED","binance","SPOT"]);
    const raw=JSON.stringify([scope,row.id,row.created_ns,null,row.reserved_cash,row.reserved_qty,null]);
    const bytes=await crypto.subtle.digest("SHA-256",new TextEncoder().encode(raw));
    const legacy="review-v1:"+Array.from(new Uint8Array(bytes),v=>v.toString(16).padStart(2,"0")).join("");
    localStorage.setItem(legacy+":seen","1");
    localStorage.setItem(legacy+":notified","1");
    show("legacy",true);
  });
  const empty=()=>page.getByText("No unresolved reviews on this account.").waitFor();
  await empty();
  assert.ok(await page.evaluate(()=>!Object.keys(localStorage).some(k=>k.startsWith("review-v1:"))));
  for(const patch of [{fees:"0.11"},{reserved_fee:"0.19"},{liability:"UNKNOWN"},
    {cancel_state:"CANCEL_HISTORY_UNVERIFIED"},{filled:"1.1"},{released:"0.1"},
    {fills:[{native_trade_id:"2",fee:"0.11",fee_asset:"BNB"},{native_trade_id:"1",fee:"0",fee_asset:"BNB"}]}]) {
    const before=await page.evaluate(()=>{
      window.revision++;
      window.rows[25]._activity_rank=window.revision;
      window.rows[25].fills.reverse();
      const count=calls.length;
      show("legacy",true);
      return count;
    });
    await page.waitForFunction(n=>calls.length>n,before);
    await empty();
    await page.evaluate(change=>{Object.assign(window.rows[25],change);show("legacy")},patch);
    await button("Review orders").click();
    await page.getByText("asset-26",{exact:true}).waitFor();
    assert.equal(await orders.count(),1);
    await button("Delete").click();
    await button("Confirm deletion").click();
    await empty();
  }
  assert.ok(await page.evaluate(()=>calls.every(c=>c.pendingOnly||c.account==="first")));
  console.log("PASS v1 dismissal migration, stable refresh, isolated fees, holds, liability, cancellation, fills and releases");
  await page.evaluate(()=>many());
  await page.getByText("asset-99",{exact:true}).waitFor();
  assert.equal(await orders.count(),25);
  assert.deepEqual(await page.evaluate(()=>calls.filter(c=>c.account==="third").map(c=>c.cursor)),[null,"25",null,"25"]);
  await button("Next").click();
  await page.getByText("asset-26",{exact:true}).waitFor();
  assert.equal(await orders.count(),2);
  assert.deepEqual(await orders.locator("strong").allTextContents(),["asset-25","asset-26"]);
  console.log("PASS arrival invalidates the first projection, one clean restart, pagination without loss or duplication");
  await page.evaluate(()=>{window.invalid=true;show("manual",true)});
  await page.getByText("Pending reviews unavailable. Refresh to retry.").waitFor();
  assert.equal(await orders.count(),0);
  await page.evaluate(()=>{window.invalid=false});
  await button("Refresh").click();
  await page.getByText("manual-asset",{exact:true}).click();
  await page.getByText(/Original request · ticket/).waitFor();
  assert.equal(await button("Review cancellation").count(),0);
  assert.equal(await button("Delete").count(),1);
  assert.deepEqual(errors,[]);
  console.log("PASS incompatible reply, explicit refresh, sparse scan and read-only manual reconciliation");
} catch(error) {
  console.error((await page.locator("body").innerText()).slice(-900));
  throw error;
} finally {
  await browser.close();
}
