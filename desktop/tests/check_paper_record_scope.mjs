// One mounted PAPER view, synthetic read-only IPC and an offline browser.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const fixture = `
import {createRoot} from "react-dom/client";
import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
import {TradingRecords} from "./src/pages/lane/TradingRecords";
import {RefreshProvider} from "./src/refresh";

const client = new QueryClient();
let lane = {lane_id:"reused", mode:"PAPER", principal:"local", generation:1, account:"first",
  venue:"sim", product:"SPOT", instrument:"BTCUSD", strategies:["sample","other"], files:[], modified_at_ns:1, read_only:true};
const list = () => ({lanes:[lane],root:null,read_only:true});
window.replaceAccount = account => {
  lane = {...lane,account};
  client.setQueryData(["lanes"],list());
};
window.calls = [];
window.__TAURI_INTERNALS__ = {invoke:async (name,args) => {
  const account = lane.account;
  window.calls.push([account,name,args]);
  if (name === "lanes_list") return list();
  if (name === "paper_transition") {
    const resume = args.operation === "resume-paused-strategy";
    const approved = !resume || (args.approvalRef === "worker-ok" && args.gatewayApprovalRef === "gateway-review");
    return {available:true, command_id:args.commandId, digest:"f".repeat(64), generation:3, service_epoch:2,
      gateway_approval_ref:resume ? "gateway-review" : null, approved, reason:approved ? "READY" : "RESUME_APPROVAL_REQUIRED",
      state:args.confirmedDigest ? (resume ? "RESUME_LAUNCHED" : "PAUSE_PENDING") : "REVIEWED"};
  }
  if (name === "lanes_installations") {
    if (account === "active" || account === "paused") return {available:true,installations:[
      {install_id:"latest",strategy_id:"sample",strategy_version:"2",current:true,
       stage:account === "active" ? "ACTIVE" : "PAUSED",run_digest:(account === "active" ? "a":"b").repeat(64)}]};
    if (account === "second") await new Promise(resolve => {window.finishLookup = resolve;});
    return {available:true, installations:account === "third" ? [] :
      ["latest","older"].map(install_id => ({install_id,strategy_id:"sample",
        strategy_version:account+"-"+install_id,current:install_id==="latest",
        stage:install_id==="older" ? "ACTIVE" : "STOPPED"}))};
  }
  if (name === "lanes_versions") return {available:true,data:{strategies:[
    {strategy_id:args.strategyId,strategy_version:account+"-live",stage:"STOPPED"}
  ]}};
  if (name === "lanes_history" || name === "lanes_strategy") {
    const source = args.installId || args.strategyId;
    const instrument = [account,source,args.offset].join("-");
    return {available:true, view:{strategy_id:"sample"}, data:args.section === "fills" ? [{instrument}] : {},
      next_offset:args.offset === 0 ? 25 : null};
  }
  throw Error("Unexpected IPC "+name);
}};
createRoot(document.querySelector("#root")).render(<QueryClientProvider client={client}>
  <RefreshProvider><TradingRecords language="en" mode="PAPER"/></RefreshProvider>
</QueryClientProvider>);
`;
const bundle = esbuild.buildSync({
  stdin:{contents:fixture,loader:"tsx",resolveDir:fileURLToPath(new URL("../", import.meta.url))},
  loader:{".png":"empty",".svg":"empty",".css":"empty"},
  write:false,bundle:true,jsx:"automatic",define:{"process.env.NODE_ENV":'"production"'}
});
const browser = await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_PATH});
try {
  const page = await browser.newPage({offline:true});
  const errors = [];
  page.on("pageerror", error => { errors.push(String(error)); console.error(error); });
  page.setDefaultTimeout(5000);
  await page.route("**/*", route => route.request().isNavigationRequest()
    ? route.fulfill({ contentType:"text/html", body:'<div id="root"></div>' }) : route.abort());
  await page.goto("https://fixture.invalid/");
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  const source = page.locator("#record-source");
  const expectFill = text => page.locator(".lane-report").getByText(text,{exact:true}).waitFor();
  await source.selectOption("older");
  await page.getByRole("tab",{name:"Fills",exact:true}).click();
  await expectFill("first-older-0");
  await page.getByText("Archived installation · read only",{exact:true}).waitFor();
  assert.equal(await page.getByText("Review pause",{exact:true}).count(),0);
  await page.getByRole("button",{name:"Next page",exact:true}).click();
  await expectFill("first-older-25");
  await page.evaluate(() => window.replaceAccount("second"));
  await page.waitForFunction(() => Boolean(window.finishLookup));
  assert.doesNotMatch(await page.locator(".trading-main").innerText(),/first-(older|latest)/);
  await page.evaluate(() => window.finishLookup());
  await expectFill("second-latest-0");
  assert.equal(await source.inputValue(),"latest");
  await source.selectOption("current");
  await expectFill("second-sample-0");
  await page.evaluate(() => window.replaceAccount("third"));
  await expectFill("third-sample-0");
  const calls = await page.evaluate(() => window.calls);
  assert.ok(calls.every(([,name]) => name.startsWith("lanes_")),JSON.stringify(calls.map(([,name])=>name)));
  assert.ok(!calls.some(([account,name,args]) => account !== "first" && name === "lanes_history"
    && (args.offset !== 0 || args.installId !== "latest")));
  assert.deepEqual(errors,[]);
  console.log("PASS reused PAPER lane clears the old installation and page, then reads the new account's current fills");
  const button = name => page.getByRole("button",{name, exact:true});
  await page.evaluate(() => window.replaceAccount("active"));
  await page.getByText("Review pause",{exact:true}).click();
  await button("Check installation").click();
  await button("Confirm pause").waitFor();
  await page.getByLabel("Command ID").fill("paper-operator");
  assert.equal(await button("Confirm pause").count(),0);
  await button("Check installation").click();
  await button("Confirm pause").click();
  await page.getByText(/Pause requested.*final checkpoint/).waitFor();

  await page.evaluate(() => window.replaceAccount("paused"));
  await page.getByText("Review resumption",{exact:true}).click();
  await button("Check installation").click();
  await page.getByText(/Approve the Worker and shared gateway separately/).waitFor();
  assert.equal(await button("Confirm resume").count(),0);
  await page.getByLabel("Worker approval reference").fill("worker-ok");
  await button("Check installation").click();
  await button("Confirm resume").click();
  await page.getByText(/Verification started.*final state/).waitFor();
  const sent = (await page.evaluate(() => window.calls)).filter(([,name,args]) =>
    name === "paper_transition" && args.confirmedDigest);
  assert.deepEqual(sent.map(([account,,args]) => [account,args.operation,args.runDigest,args.confirmedDigest]),[
    ["active","pause-strategy","a".repeat(64),"f".repeat(64)],
    ["paused","resume-paused-strategy","b".repeat(64),"f".repeat(64)],
  ]);
  assert.equal(sent[0][2].commandId,"paper-operator");
  assert.equal(sent[1][2].approvalRef,"worker-ok");
  assert.equal(sent[1][2].gatewayApprovalRef,"gateway-review");
  assert.deepEqual(errors,[]);
  console.log("PASS current PAPER pause and reviewed resumption require explicit confirmation and retain pending status");
} finally {
  await browser.close();
}
