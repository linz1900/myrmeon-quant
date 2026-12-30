// Render the six actual bridge responses retained by x01_ledger.py.
// No account, registration, STATUS, PostgreSQL or Tauri process is used here.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const root = fileURLToPath(new URL("../", import.meta.url));
const bytes = readFileSync(process.argv[2]);
assert.equal(createHash("sha256").update(bytes).digest("hex"), process.argv[3]);
const input = JSON.parse(bytes);
assert.deepEqual(input.map(c => c.owner.contract_id), ["original", "successor"]);
const entry = `
import {createRoot} from "react-dom/client";
import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
import {ContractLedger} from "./src/pages/lane/ContractLedger";
import {activitySnapshot} from "./src/pages/lane/accountOrders";
const root=createRoot(document.getElementById("root"));
window.calls=[];
window.__TAURI_INTERNALS__={invoke:async (name,args)=>{
  const r=args.request;
  calls.push([name,r.operation,r.section,r.offset,r.id]);
  const source=sourcePages.find(c=>c.id===r.id);
  if(name!=="manual_live_contract" || r.operation!=="HISTORY" || !source || r.offset!=="0") throw Error("Unexpected query");
  return structuredClone(source.pages[r.section]);
}};
window.draw=i=>{
 const c=sourcePages[i];
 const row=c.pages.orders.data[0];
 const projection=activitySnapshot({account:c.account,scope:{account:c.account,writer_instance_id:"fixture",lane_id:c.lane},
   complete:true,requests:[],orders:[{...row,_strategy_id:c.owner.strategy_id,_capital_owner:c.owner}]},c.account);
 const [order]=projection.orders;
 if(!order._target||order._target.contract!==c.owner.contract_id||order.cancelable)throw Error("Wrong owner");
 root.render(<QueryClientProvider client={new QueryClient()} key={i}>
   <section className="panel order-contract-detail"><ContractLedger id={c.id} target={order._target}
      language="en" scopeKey={c.account} onRefresh={()=>{throw Error("Unexpected refresh")}}/></section>
 </QueryClientProvider>);
};
draw(0);
`;
const bundle=esbuild.buildSync({
  stdin:{contents:entry,loader:"tsx",resolveDir:root},loader:{".png":"empty",".css":"empty",".svg":"empty"},
  bundle:true,write:false,jsx:"automatic",define:{"process.env.NODE_ENV":'"production"'}
});
const browser=await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_PATH});
try {
  const errors=[];
  const page=await browser.newPage({offline:true});
  page.setDefaultTimeout(5000);
  page.on("pageerror", e=>errors.push(e.message));
  await page.route("**/*", r=>r.request().isNavigationRequest()
    ? r.fulfill({contentType:"text/html",body:'<div id="root"></div>'}) : r.abort());
  await page.goto("https://fixture.invalid/");
  await page.evaluate(rows=>{window.sourcePages=rows},input);
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  const button=name=>page.getByRole("button",{name,exact:true});
  const expected=[];
  for(const [i,c] of input.entries()){
    if(i) await page.evaluate(()=>window.draw(1));
    const placed=c.pages.orders.data[0],decision=c.pages.decisions.data[0];
    await page.locator(".order-line").waitFor();
    await page.locator(".order-line").click();
    assert.equal(await button("Review cancellation").count(),0);
    await button("Fills").click();
    const fills=page.locator(".ledger-table tbody tr");
    await fills.first().waitFor();
    const trades=i?["703"]:["701","702"];
    assert.equal(await fills.count(),trades.length);
    for(const [n,id] of trades.entries()){
      const row=fills.nth(n);
      await row.locator("summary").click();
      const text=await row.innerText();
      assert.ok(text.includes(placed.id)&&text.includes(id)&&text.includes("Selected order"),text);
      assert.equal((await row.locator("td").nth(3).innerText()).trim(),c.pages.fills.data[n].qty);
      assert.equal((await row.locator("td").nth(4).innerText()).trim(),
        c.pages.fills.data[n].fee+" "+c.pages.fills.data[n].fee_asset);
    }
    await button("Decisions").click();
    await page.getByText(/Accepted and rejected decisions only/).waitFor();
    assert.equal(await fills.count(),1);
    const text=await fills.first().textContent();
    assert.ok(text.includes(decision.event_id)&&text.includes(decision.decision)&&text.includes(placed.instrument),text);
    expected.push(...["orders","fills","decisions"].map(s=>["manual_live_contract","HISTORY",s,"0",c.id]));
    assert.deepEqual(await page.evaluate(()=>window.calls),expected);
    console.log("PASS rendered",c.owner.contract_id,placed.instrument,placed.qty,"trade IDs",trades.join(","),"and order, quantity, fee, decision IDs");
  }
  assert.deepEqual(errors,[]);
} finally {
  await browser.close();
}
