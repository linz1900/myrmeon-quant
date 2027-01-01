// Invoked by check_cancel_retry.py with a private bridge fixture and intercepted IPC.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const input = JSON.parse(readFileSync(0, "utf8"));
const entry = `
import {createRoot} from "react-dom/client";
import {Orders, orderProgress} from "./src/pages/lane/OrderActivity";
import {activitySnapshot} from "./src/pages/lane/accountOrders";
const root = createRoot(document.body);
window.calls = [];
window.__TAURI_INTERNALS__ = {invoke: async (name,{request})=>{
  window.calls.push({name,request});
  return new Promise(resolve=>{window.complete=resolve});
}};
window.progress = orderProgress;
window.show = (changes={}, actions=["CANCEL"])=>{
  const page = structuredClone(window.fixture);
  Object.assign(page.orders[0], changes);
  Object.assign(page.requests[0], {state:page.orders[0].state, available_actions:actions});
  const {orders} = activitySnapshot(page,"demo");
  root.render(<Orders rows={orders} account="demo" language="en"/>);
};
show();`;
const bundle = esbuild.buildSync({
  stdin: { contents: entry, loader: "tsx", resolveDir: process.cwd() },
  loader: { ".png": "empty", ".svg": "empty", ".css": "empty" },
  write: false, bundle: true, jsx: "automatic", define: { "process.env.NODE_ENV": '"production"' }
});
const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
try {
  const page = await browser.newPage({offline:true});
  const errors = [];
  page.on("pageerror", error=>errors.push(String(error)));
  page.setDefaultTimeout(5000);
  await page.evaluate(data=>{ window.fixture=data; }, input);
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  const review = page.getByRole("button",{name:"Review cancellation",exact:true});
  const confirm = page.getByRole("button",{name:"Confirm cancellation",exact:true});
  const detail = page.locator(".order-detail");
  await page.locator("button.order-line").click();
  await review.waitFor();
  assert.match(await detail.textContent(), /Open remainder verified.*3\.5.*0\.14.*Released 0/);
  await page.evaluate(()=>{
    const row = fixture.orders[0];
    const eligible = overrides=>progress({...row,...overrides},true).canCancel;
    for (const cancel_state of ["CANCEL_REFUSED","PENDING","CANCEL_REQUESTED","CANCEL_WRITER_STARTED",
      "CANCEL_HANDED_OFF","CANCEL_POSSIBLY_SENT","CANCEL_HISTORY_UNVERIFIED","UNRECOGNIZED"]) {
      if (eligible({cancel_state})) throw Error(cancel_state);
    }
    for (const state of ["UNKNOWN","INSTALLED","SENT","FILLED","CANCELED","EXPIRED","REJECTED","PROVEN_NOT_SENT"]) {
      if (eligible({state})) throw Error(state);
    }
    if (eligible({cancelable:false}) || eligible({cancel_state:null,cancel_attempt:"attempt"}) ||
        !eligible({state:"ACKED"}) || !eligible({cancel_state:"CANCEL_PROVEN_NOT_SENT"}) ||
        !eligible({cancel_state:null,cancel_transport:"CANCEL_REFUSED_OPEN"})) throw Error("eligibility");
  });
  await review.click();
  await confirm.waitFor();
  await page.evaluate(()=>show({revision:"c".repeat(64)}));
  await confirm.waitFor({state:"detached"});
  await page.evaluate(()=>show({},[]));
  await review.waitFor({state:"detached"});
  await page.evaluate(()=>show({cancel_state:"CANCEL_REFUSED"}));
  await detail.getByText(/Order status unverified/).waitFor();
  assert.equal(await review.count(),0);
  await page.evaluate(()=>show());
  await review.click();
  await confirm.waitFor();
  assert.deepEqual(await page.evaluate(()=>window.calls),[]);
  await confirm.evaluate(button=>{button.click(); button.click();});
  await confirm.waitFor({state:"detached"});
  await page.evaluate(()=>{
    window.complete({status:"OK"});
    show({cancel_state:"CANCEL_HANDED_OFF",revision:"d".repeat(64),cancelable:false},[]);
  });
  await detail.getByText(/Cancellation handed off/).waitFor();
  assert.equal(await review.count(),0);
  assert.match(await detail.textContent(), /3\.5.*0\.14.*Released 0/);
  const calls = await page.evaluate(()=>window.calls);
  assert.equal(calls.length,1);
  assert.equal(calls[0].name,"manual_live_contract");
  assert.deepEqual(errors,[]);
  process.stdout.write(JSON.stringify(calls[0].request));
} finally {
  await browser.close();
}
