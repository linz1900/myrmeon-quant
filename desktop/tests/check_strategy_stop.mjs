// In-memory React fixture with synthetic IPC only. No Tauri, service, account or venue.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "vite";

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE || "playwright-core");
const entry = resolve("tests/strategy-stop.jsx").replaceAll("\\", "/");
const result = await build({
  configFile: false, logLevel: "error", esbuild: { jsx: "automatic" },
  define: { "process.env.NODE_ENV": JSON.stringify("production") },
  plugins: [{
    name: "strategy-stop-fixture",
    resolveId(id) { if (id === entry) return id; },
    load(id) {
      if (id !== entry) return;
      return `import { createRoot } from "react-dom/client";
        import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
        import { ContractManagement } from "../src/pages/lane/ContractManagement";
        const root = createRoot(document.body);
        const client = new QueryClient();
        window.replaceReceipts = () => client.setQueryData(["contract-monitor", "submitted"], window.receipts());
        window.show = (scopeKey, language="en") => root.render(<QueryClientProvider client={client}>
          <ContractManagement account="owner" accountLabel="Main account" language={language} scopeKey={scopeKey}
            submitted={"f".repeat(32)} />
        </QueryClientProvider>);
        window.show("first");`;
    }
  }],
  build: { write: false, minify: false, rollupOptions: { input: entry } }
});
const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
try {
  const page = await browser.newPage();
  for (const file of ["src/styles.css", "src/pages/lane/ContractMonitor.css", "src/pages/lane/ManualLive.css"]) {
    await page.addStyleTag({content: readFileSync(file, "utf8")});
  }
  const errors = [];
  page.on("pageerror", error => errors.push(String(error)));
  page.setDefaultTimeout(5000);
  await page.route("**/*", route => route.abort());
  await page.evaluate(() => {
    const original = { id:"submitted", strategy:"bot", account:"owner", contract_id:"capital", submitted:1,
      order_binding:{lane_id:"lane", contract_id:"capital", generation:4, grant_id:"grant", grant_generation:9} };
    const review = { ...original, contract:"capital", revision:"review", restored:true, continuous:true,
      stopped:false, additional_book:true, capital_stop_generation:4, observed_at_ns:"1800000000000000000",
      lease_active:true, send_control:"AUTHORIZED", orders:[], orders_state:"CLEAR", unknown_count:0 };
    const receipt = { schema:"myrmeon-strategy-stop-receipt/1", id:"submitted", strategy:"bot", account:"owner",
      contract:"capital", revision:"review", target:"CAPITAL_CONTRACT", generation:4, command_id:"command",
      received_at_ns:"1800000000000000001", durable_ack:true, replayed:true };
    window.stops = [];
    window.emergencies = [];
    window.historyReads = [];
    window.prefix = 44;
    window.mode = "review";
    window.receipts = () => [
      window.corrupt ? {...original, receipt:"RECEIPT_UNAVAILABLE"} :
        window.mode === "tag" ? {...original, order_binding:undefined} : original,
      { ...original, id:"prior", contract_id:"retired", submitted:0 },
      { id:"f".repeat(32), strategy:"?", submitted:0, receipt:"RECEIPT_UNAVAILABLE" }];
    window.__TAURI_INTERNALS__ = { async invoke(method, {request}) {
      if (method === "funding_view") return { environment:"live", account_id:"owner", stage:"READY",
        books:[{ strategy_id:"bot", contract:"capital", allocation_id:"allocation" }] };
      if (method !== "manual_live_contract") throw Error(method);
      if (!request) return window.receipts();
      if (request.id === "f".repeat(32)) { window.invalidRead = request; throw Error("Bad receipt"); }
      if (request.operation === "HISTORY") {
        window.historyReads.push(request);
        const first = request.offset === "0";
        const row = first ? { id:"a".repeat(64), state:"FILLED", instrument:"First", filled_qty:"1" }
          : { id:"b".repeat(64), state:"UNKNOWN", instrument:"Disputed", filled_qty:"0",
              handed_off:true, cancel_state:"CANCEL_HISTORY_UNVERIFIED", reserved_cash:"100.1", liability:"RESERVED" };
        return { id:"prior", contract_id:"retired", section:"orders", order_scope:"LIVE_CONTRACT",
          source:"journal", coverage:"LANE_JOURNAL_STREAM", journal_stream:"original",
          durable_prefix:window.prefix, durable_digest:"c".repeat(64),
          offset:Number(request.offset), next_offset:first?1:null, data:[row], total:2,
          execution_metrics:{orders:2, fills:1, unresolved_orders:1, unknown_orders:1, failed_orders:0,
            partially_filled_orders:0} };
      }
      if (request.id === "prior") {
        window.inspected = request;
        return { ...review, id:"prior", contract_id:"retired", contract:"retired" };
      }
      if (request.operation === "EMERGENCY_STOP") {
        window.emergencies.push(request);
        return {schema:"myrmeon-operator-account-stop/1", id:request.id, account:"owner",
          stopped:true, send_control:"PARENT_STOP", stop_durable:window.durable};
      }
      if (request.operation === "STOP_STRATEGY") {
        window.stops.push(request);
        const { invalid, ...overrides } = window.override ?? {};
        window.mode = invalid ? "review" : "pending";
        return { ...receipt, ...overrides };
      }
      if (request.operation !== "STATUS") throw Error(request.operation);
      if (window.mode === "pending") return new Promise(resolve => { window.release = () => resolve(null); });
      if (window.mode === "offline") throw Error("offline");
      if (window.mode === "receipt") return receipt;
      if (window.mode === "review") return review;
      if (window.mode === "tag") return { ...review, additional_book:false, capital_stop_generation:null };
      return { ...review, revision:"risk-update", observed_at_ns:"1800000000000000003", stopped:true,
        stop_durable:null, orders_state:"UNKNOWN", unknown_count:1, orders:[{ id:"open-order", state:"UNKNOWN" }],
        ...window.mode };
    }};
  });
  await page.addScriptTag({content:result.output.find(chunk => chunk.isEntry).code, type:"module"});
  const button = name => page.getByRole("button",{name,exact:true});
  const panel = page.locator(".contract-inspector");
  const proof = panel.locator(".monitor-notice");
  const checkProof = async () => {
    assert.match(await proof.innerText(), /Replay received[\s\S]*owner · bot · Capital contract capital · Generation 4[\s\S]*command[\s\S]*Reviewed revision review/);
    assert.equal(await proof.locator("time").getAttribute("datetime"), "2027-01-15T08:00:00.000Z");
  };
  const search = page.locator(".monitor-search input");
  const cards = page.locator(".monitor-card");
  const damaged = page.getByRole("alert").filter({ hasText:"f".repeat(32) });
  await damaged.waitFor();
  assert.match(await damaged.innerText(), /Read only/);
  assert.equal(await damaged.locator("button, input, a").count(), 0);
  assert.equal(await button("Inspect latest submission").count(), 0);
  assert.equal(await button("Open original receipt").count(), 0);
  assert.equal(await page.evaluate(() => window.invalidRead), undefined);
  console.log("PASS damaged receipt is read-only beside independently manageable contracts");
  await search.fill("unrelated");
  await cards.waitFor({state:"detached"});
  await search.fill("main bot");
  const current = cards.filter({hasText:"Contract capital"});
  await current.waitFor();
  assert.match(await current.innerText(), /Main account · Contract capital/);
  await current.locator(".monitor-state.running").waitFor();
  assert.match(await current.locator(".monitor-title").innerText(), /bot[\s\S]*Contract version 4[\s\S]*Running/);
  assert.equal(await current.locator(".monitor-card-details").evaluate(el => el.open), false);
  await page.setViewportSize({width:540, height:740});
  assert.equal(await current.evaluate(el => el.scrollWidth <= el.clientWidth), true);
  assert.equal(await current.getByRole("button", {name:"Manage", exact:true}).isVisible(), true);
  await page.setViewportSize({width:1280, height:720});
  await search.fill("retired");
  await current.waitFor({state:"detached"});
  assert.equal(await cards.count(), 1);
  assert.equal(await cards.locator(".monitor-version").innerText(), "Contract version —");
  assert.equal(await button("Manage").count(), 0);
  console.log("PASS matched contract generation, narrow layout, runtime state and mismatched historical binding");
  await button("Inspect receipt").click();
  await page.waitForFunction(() => window.inspected?.id === "prior");
  assert.equal(await page.evaluate(() => window.inspected.operation), "STATUS");
  await panel.getByText("Order history", { exact:true }).click();
  await panel.getByText(/Orders on this page 1/).waitFor();
  assert.match(await panel.innerText(), /All pages · Orders 2 · Fills 1[\s\S]*Unresolved 1 · Unknown 1/);
  await button("Next").click();
  await panel.getByText("Disputed", {exact:true}).waitFor();
  assert.match(await panel.innerText(), /Handed off[\s\S]*Cancellation history incomplete[\s\S]*Funds reserved/);
  await panel.getByText("Disputed", {exact:true}).click();
  assert.equal(await button("Review cancellation").count(), 0);
  assert.match(await panel.innerText(), /100\.1/);
  await page.evaluate(() => { window.prefix++; });
  await button("Previous").click();
  await panel.getByText(/Journal or contract scope changed/).waitFor();
  assert.doesNotMatch(await panel.innerText(), /Disputed|All pages · Orders/);
  await button("Refresh history").click();
  await panel.getByText(/Orders on this page 1/).waitFor();
  assert.deepEqual(await page.evaluate(() => window.historyReads),
    ["0","1","0","0"].map(offset => ({id:"prior",operation:"HISTORY",section:"orders",offset})));
  console.log("PASS historical scope, later-page uncertainty, changed Journal and explicit restart");
  assert.equal(await page.evaluate(() => window.stops.length), 0);
  await search.fill("");
  await page.evaluate(() => { window.mode = {capital_stop_generation:5, stopped:false}; });
  await button("Manage").click();
  await panel.getByText(/Status unknown/).waitFor();
  assert.equal(await button("Stop this strategy").count(), 0);
  assert.doesNotMatch(await panel.innerText(), /Snapshot revision|open-order/);
  assert.equal(await page.evaluate(() => window.stops.length), 0);
  await page.evaluate(() => { window.mode = "review"; });
  console.log("PASS reused contract name cannot expose a successor snapshot before any stop");
  for (const durable of [true,false]) {
    await page.evaluate(value => { window.durable = value; }, durable);
    await button("Manage").click();
    await button("Emergency account stop").click();
    await button("Confirm Emergency account stop").click();
    await panel.getByText("Emergency stop confirmed for this account").waitFor();
    assert.match(await panel.innerText(), durable ? /recorded durably/ : /Persistence is unconfirmed/);
    assert.doesNotMatch(await panel.innerText(), /Status unknown|Snapshot revision|open-order|Contract policy/);
    assert.equal(await button("Stop this strategy").count(), 0);
    assert.equal(await button("Emergency account stop").count(), 0);
  }
  assert.deepEqual(await page.evaluate(() => window.emergencies), Array(2).fill({id:"submitted",operation:"EMERGENCY_STOP"}));
  console.log("PASS account emergency stop survives a contract replacement without successor controls or automatic retry");
  async function stop() {
    await button("Manage").click();
    await button("Stop this strategy").click();
    await button("Confirm Stop this strategy").click();
  }
  await stop();
  await page.waitForFunction(() => !!window.release);
  await checkProof();
  assert.doesNotMatch((await cards.allInnerTexts()).join(" "), /Running/);
  await page.evaluate(() => window.release());
  await panel.getByText(/Status unknown/).waitFor();
  await checkProof();
  const refresh = async mode => {
    await page.evaluate(value => { window.mode = value; }, mode);
    await button("Refresh contract").click();
  };
  for (const mode of ["offline","receipt","review",{account:"other"},{contract:"other"},{strategy:"other"},
    {id:"other"},{capital_stop_generation:5},{revision:""},{observed_at_ns:"1800000000000000001"}]) {
    await refresh(mode);
    await panel.getByText(/Status unknown/).waitFor();
    await checkProof();
    assert.doesNotMatch(await panel.innerText(), /Snapshot revision|Sending stopped|Contract policy/);
  }
  // A durable contract stop must not disable the separate account stop.
  await refresh({stop_durable:true, send_control:"AUTHORIZED"});
  await panel.getByText(/Snapshot revision risk-update/).waitFor();
  await checkProof();
  assert.match(await panel.innerText(), /Strategy unknown 1[\s\S]*open-order/);
  assert.equal(await button("Emergency account stop").isEnabled(), true);
  await refresh({observed_at_ns:"1800000000000000002"});
  await panel.getByText(/Status unknown/).waitFor();
  await checkProof();
  await refresh({observed_at_ns:"1800000000000000004",stopped:false});
  await panel.getByText(/conflicts with the earlier stop receipt/).waitFor();
  await checkProof();
  await page.evaluate(() => { window.mode = "offline"; });
  await button("Refresh").click();
  await panel.getByText(/Status unknown/).waitFor();
  await checkProof();
  assert.deepEqual(await page.evaluate(() => window.stops), [{id:"submitted",operation:"STOP_STRATEGY",revision:"review"}]);
  console.log("PASS immediate receipt, null/offline/stale/foreign reads, independent revision, unknown order and no retry");
  await page.evaluate(() => { window.mode = "review"; window.show("second"); });
  await panel.waitFor({state:"hidden"});
  for (const invalid of [{ revision:"wrong" },{ generation:5 },{ account:"other" },{ strategy:"other" },
    { contract:"other" },{ id:"other" },{ target:"STRATEGY_TAG", generation:null },{ durable_ack:1 },
    { replayed:"true" },{ received_at_ns:"" },{ command_id:"" }]) {
    await page.evaluate(value => { window.override = { ...value, invalid:true }; }, invalid);
    await stop();
    await panel.getByText(/Stop receipt unverified/).waitFor();
    assert.equal(await proof.count(),0);
  }
  await page.evaluate(() => {
    window.mode = "tag";
    window.replaceReceipts();
    window.override = { target:"STRATEGY_TAG", generation:null, replayed:false };
    window.show("third");
  });
  await panel.waitFor({state:"hidden"});
  await stop();
  await proof.getByText(/Strategy tag only/).waitFor();
  await page.evaluate(() => window.show("third","zh"));
  await proof.getByText(/仅策略标签/).waitFor();
  assert.match(await proof.innerText(),/回执接收时间/);
  await page.evaluate(() => { window.mode = "review"; window.replaceReceipts(); window.show("fourth"); });
  await panel.waitFor({state:"hidden"});
  await page.evaluate(() => window.release());
  await button("Manage").click();
  await button("Stop this strategy").waitFor();
  assert.equal(await proof.count(),0);
  await button("Stop this strategy").click();
  await button("Confirm Stop this strategy").waitFor();
  const before = await page.evaluate(() => { window.corrupt = true; return window.stops.length; });
  await button("Refresh").click();
  await panel.waitFor({state:"hidden"});
  assert.equal(await button("Confirm Stop this strategy").count(), 0);
  assert.equal(await page.evaluate(() => window.stops.length), before);
  console.log("PASS refresh drops stale controls when an open receipt becomes unavailable");
  assert.deepEqual(errors,[]);
  console.log("PASS rejected invalid receipts, tag-only receipt in EN/ZH and isolation across registration changes");
} finally {
  await browser.close();
}
