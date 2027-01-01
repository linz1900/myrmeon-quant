// Offline React interaction. Playwright uses one in-memory page, with all IPC
// handled by the fixture. No Tauri process, MCP, account, or live data.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE || "playwright-core");
const root = fileURLToPath(new URL("..", import.meta.url));
const entry = resolve(root, "tests/receipt-entry.jsx").replaceAll("\\", "/");
const result = await build({
  root, configFile: false, logLevel: "error", esbuild: { jsx: "automatic" },
  define: { "process.env.NODE_ENV": JSON.stringify("production") },
  plugins: [{
    name: "fixture",
    resolveId(id) { if (id === entry) return id; },
    load(id) {
      if (id !== entry) return;
      return `import {createRoot} from "react-dom/client";
        import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
        import {NewBacktest} from "../src/pages/research/NewBacktest";
        createRoot(document.body).render(<QueryClientProvider client={new QueryClient()}>
          <NewBacktest language="en" notify={() => {}} onAccepted={id => window.tasks.push(id)} />
        </QueryClientProvider>);`;
    }
  }],
  build: { write: false, minify: false, rollupOptions: { input: entry } }
});
const code = result.output.find(chunk => chunk.isEntry).code;
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.CHROMIUM_PATH || undefined,
  args: ["--disable-background-networking", "--disable-component-update", "--disable-sync",
         "--host-resolver-rules=MAP * ~NOTFOUND"],
});
try {
  const page = await browser.newPage();
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on("pageerror", e => errors.push(String(e)));
  await page.route("**/*", route => route.fulfill({ contentType: "text/html", body: "<html><body></body></html>" }));
  await page.goto("http://127.0.0.1/");
  await page.evaluate(() => {
    const command = n => "desk-" + n.toString(16).padStart(32, "0");
    const task = n => "task-" + n.toString(16).padStart(24, "0");
    let next = 98;
    const base = { state: "RESERVED", payload_sha256: "a".repeat(64) };
    const point = "1700000000000000123";
    const segment = {status: "SNAPSHOT_ONLY", segment_key: "d".repeat(64), start_ns: point,
      end_ns: point, market_id: "123", outcome: "yes", channels: {BOOK_SNAPSHOT: 1}};
    const unresolved = Array.from({length: 23}, (_, i) => ({ command_id: command(i+1), state: "UNKNOWN" }));
    const spot = {venue:"sim", product:"SPOT", instrument:"BTCUSDT"};
    const dataset = { ...spot, alias:"book", channel:"BOOK_SNAPSHOT", availability:"LOCAL_AVAILABLE",
      format:"SYNTHETIC_SPOT_BOOK_JSONL", provenance:"USER_PROVIDED" };
    window.calls = [];
    window.tasks = [];
    window.__TAURI_INTERNALS__ = { async invoke(method, args = {}) {
      window.calls.push({method, args});
      if (window.pause === method) {
        window.pause = null;
        await new Promise(resolve => { window.resume = () => { window.resume = null; resolve(); }; });
      }
      switch (method) {
        case "research_pending": {
          const rows = unresolved.filter(item => !args.after || item.command_id > args.after);
          return {pending: rows.slice(0, 20), after: rows.length > 20 ? rows[19].command_id : null};
        }
        case "research_activity":
          if (args.commandId === command(101)) return {command_id: args.commandId, state: "UNSENT"};
          if (args.commandId === command(21) || args.commandId === command(100)) {
            const index = unresolved.findIndex(item => item.command_id === args.commandId);
            if (index >= 0) unresolved.splice(index, 1);
            return {command_id: args.commandId, state: "ACCEPTED", task_id: task(args.commandId === command(21) ? 21 : 100)};
          }
          return {command_id: args.commandId, state: "UNKNOWN"};
        case "research_prepare_example": return {submit: {target_id: "synthetic"}};
        case "research_reserve": return {...base, command_id: command(++next)};
        case "research_submit":
          if (args.commandId === command(102) || args.commandId === command(103)) {
            return {...base, command_id: args.commandId, task_id: task(next), state: "ACCEPTED"};
          }
          window.hint = localStorage.getItem("myrmeon.v1.pendingCommand");
          throw new Error("BRIDGE_TIMEOUT");
        case "research_experiments":
          if (args.action === "segments") return {segments: [segment]};
          if (args.action !== "select") throw new Error("unexpected experiment action");
          return {segment, datasets: [{alias: "book", dataset_id: "single", sha256: window.pin ?? ""}],
            source_bindings: [{alias: "book", instrument: "pm." + "a".repeat(64), channel: "BOOK_SNAPSHOT"}],
            window: {start_ns: point, end_ns: point},
            coverage: {common: {start_ns: point, end_ns: point}, sources: [], issues: [],
              points: {}, trade_identity: "ABSENT", warmup_start_ns: point}};
        case "research_datasets": {
          const {query, offset, limit} = args;
          if (window.emptyCatalog) return {datasets:[], total:0, offset, limit};
          if (query === "retry" && !window.retried) { window.retried = true; throw Error("offline"); }
          const rows = [
            {...dataset, dataset_id:"unsigned-book", sha256:null},
            {...dataset, dataset_id:"first-book", sha256:"2".repeat(64)},
            ...Array.from({length:198}, (_, i) => ({...dataset, dataset_id:"row-" + (i+3), sha256:null})),
            {...dataset, dataset_id:"second-book", label:"retry", sha256:"3".repeat(64)},
          ].filter(row => !query || row.label === query);
          return {datasets:rows.slice(offset, offset + limit), total:rows.length, offset, limit};
        }
        case "research_targets": return {targets: [
          {...spot, target_id:"saved-spot-target", base:"BTC", quote:"USDT"},
        ]};
        case "research_strategies": return {strategies: [
          {strategy_id:"saved-spot-strategy", strategy_version:"v2", strategy_ref:"4".repeat(64),
            manifest_digest:"5".repeat(64), source_alias:"book", product:"SPOT"},
        ]};
        case "research_strategy_compose": return {strategy_ref: "f".repeat(64)};
        case "research_dataset_register": return {dataset_id: args.datasetId,
          sha256: (atob(args.contentBase64) === "B" ? "b" : "a").repeat(64)};
        case "research_target_register": return {target_id: args.targetId};
        default: throw new Error("unexpected command " + method);
      }
    }};
  });
  await page.addScriptTag({content: code, type: "module"});
  const button = name => page.getByRole("button", {name, exact: true});
  const calls = name => page.evaluate(name => calls.filter(c => c.method === name).map(c => c.args), name);
  const pause = name => page.evaluate(name => { window.pause = name; }, name);
  const paused = () => page.waitForFunction(() => !!window.resume);
  const resume = () => page.evaluate(() => window.resume());
  await button("Unresolved backtests").click();
  await pause("research_activity");
  await button("Check original request").first().click();
  await paused();
  await button("Next").click();
  await page.locator("code").getByText(/0015$/).waitFor();
  await button("Check original request").first().click();
  await page.waitForFunction(() => tasks.length === 1);
  await resume();
  await button("Previous").click();
  assert.match(await page.evaluate(() => tasks[0]), /0015$/);
  assert.equal((await calls("research_submit")).length, 0);
  console.log("PASS independent second-page lookup while the first command remains unresolved");

  await page.getByRole("radio", {name: "Custom"}).click();
  const upload = button("Validate and register data");
  const validate = button("Validate natively and save strategy");
  const submit = button("Submit custom backtest");
  const setFile = (value, name = "same.jsonl") => page.locator('input[type="file"]').setInputFiles({
    name, mimeType: "text/plain", buffer: Buffer.from(value)
  });
  const id = page.getByLabel("dataset_id", {exact: true});
  const binding = page.getByLabel("binding JSON");
  const strategy = page.locator("textarea").last();
  await setFile("A");
  await upload.click();
  await validate.click();
  await button("Register simulation target").click();
  await page.waitForFunction(() => !Array.from(document.querySelectorAll("button")).find(el => el.textContent === "Submit custom backtest").disabled);
  await setFile("oversize".repeat(66000), "large.jsonl");
  await upload.click();
  assert.ok(await submit.isDisabled());
  await setFile("A");
  await pause("research_dataset_register");
  await upload.click();
  await paused();
  await setFile("B");
  await resume();
  await validate.click();
  assert.ok(await submit.isDisabled());
  await id.fill("B");
  await upload.click();
  await validate.click();
  await binding.fill((await binding.inputValue()).replace('"book"', '"book2"'));
  assert.ok(await submit.isDisabled());
  await strategy.fill((await strategy.inputValue()).replace('"book"', '"book2"'));
  await upload.click();
  await pause("research_strategy_compose");
  await validate.click();
  await paused();
  await strategy.fill((await strategy.inputValue()) + " ");
  await resume();
  await validate.click();
  assert.equal((await calls("research_submit")).length, 0);
  await pause("research_reserve");
  await submit.click();
  await paused();
  await id.fill("B2");
  await resume();
  await upload.click();
  await validate.click();
  assert.equal((await calls("research_submit")).length, 0);
  await submit.click();
  await page.waitForFunction(() => tasks.length === 2);
  const submissions = await calls("research_submit");
  assert.equal(submissions.length, 1);
  assert.deepEqual(submissions[0].submit.datasets, [{dataset_id: "B2", alias: "book2", sha256: "b".repeat(64)}]);
  assert.equal(submissions[0].commandId, await page.evaluate(() => window.hint));
  assert.equal((await calls("research_activity")).at(-1).commandId, submissions[0].commandId);
  assert.equal(await page.getByText("Submission was explicitly rejected before task creation.").count(), 0);
  assert.equal(await button("Submit again").count(), 0);
  assert.equal(await page.evaluate(() => tasks.length), 2);
  await page.getByRole("radio", {name: "Packaged example"}).click();
  await pause("research_submit");
  await button("Run synthetic example").click();
  await paused();
  const delayed = (await calls("research_submit")).at(-1);
  assert.equal(await page.evaluate(() => localStorage.getItem("myrmeon.v1.pendingCommand")), delayed.commandId);
  assert.ok(await button("Run synthetic example").isDisabled());
  await page.getByText(delayed.commandId, {exact: true}).waitFor();
  assert.equal((await calls("research_activity")).filter(call => call.commandId === delayed.commandId).length, 0);
  await resume();
  await page.getByRole("alert").filter({hasText: "The backtest request was not sent."}).waitFor();
  assert.equal((await calls("research_activity")).at(-1).commandId, delayed.commandId);
  assert.equal((await calls("research_submit")).length, 2);
  assert.equal(await page.evaluate(() => localStorage.getItem("myrmeon.v1.pendingCommand")), null);
  await page.getByRole("radio", {name: "Custom"}).click();
  await page.getByText("Polymarket book segments", {exact:true}).click();
  await page.getByLabel("capture_id").fill("single");
  await button("Check coverage").click();
  await button("Use segment").click();
  await page.getByText(/independent snapshot Replay requires one checksum-pinned/).waitFor();
  assert.ok(await submit.isDisabled());
  await page.evaluate(() => { window.pin = "d".repeat(64); });
  await button("Use segment").click();
  await page.getByText(/Common observation bounds/).waitFor();
  await validate.click();
  await page.locator('input[type="number"]').fill("0");
  await button("Register simulation target").click();
  await submit.click();
  await page.waitForFunction(() => tasks.length === 3);
  const single = (await calls("research_submit")).at(-1);
  assert.deepEqual(single.submit.window, {start_ns:"1700000000000000123", end_ns:"1700000000000000123"});
  assert.equal(single.submit.datasets[0].sha256, "d".repeat(64));
  // Reopen Custom with a fresh selection. Reads may refetch, but registration,
  // composition and submission must remain entirely under operator control.
  const boundary = await page.evaluate(() => window.calls.length);
  await page.getByRole("radio", {name: "Packaged example"}).click();
  await page.getByRole("radio", {name: "Custom"}).click();
  const row = name => page.locator("tr").filter({hasText:name});
  const action = (name, label = "Use") => row(name).getByRole("button", {name:label, exact:true});
  const choose = async name => {
    await action(name).click();
    await action(name, "Selected").waitFor();
  };
  await row("unsigned-book").waitFor();
  assert.equal(await action("unsigned-book").and(page.locator(":enabled")).count(), 0);
  assert.ok(await action("saved-spot-strategy").isDisabled());
  assert.ok(await submit.isDisabled());
  await choose("first-book");
  await choose("saved-spot-strategy");
  assert.ok(await submit.isDisabled());
  for (let offset = 50; offset <= 200; offset += 50) {
    await button("Next datasets").click();
    await page.getByText("Datasets " + (offset + 1) + "–" + Math.min(offset + 50, 201) + " of 201").waitFor();
  }
  assert.ok(await button("Next datasets").isDisabled());
  await choose("second-book");
  await button("Previous datasets").click();
  await page.getByText("Datasets 151–200 of 201").waitFor();
  const findDataset = async value => {
    await page.getByRole("searchbox", {name:"Search datasets"}).fill(value);
    await button("Search").click();
  };
  await findDataset("missing");
  await page.getByText("No matching datasets.").waitFor();
  await findDataset("retry");
  await page.getByRole("alert").filter({hasText:"Could not load the dataset catalog."}).waitFor();
  assert.equal(await page.getByText("No matching datasets.").count(), 0);
  await button("Retry").click();
  await page.getByText("Datasets 1–1 of 1").waitFor();
  await action("second-book", "Selected").waitFor();
  await button("Clear search").click();
  await action("first-book").waitFor();
  console.log("PASS item 201 selected across pages, no matches, catalog read failure and explicit retry");
  await action("saved-spot-strategy").waitFor();
  await choose("saved-spot-strategy");
  await choose("saved-spot-target");
  assert.ok(await submit.isEnabled());
  await strategy.fill((await strategy.inputValue()) + " ");
  await action("saved-spot-strategy").waitFor();
  assert.ok(await submit.isDisabled());
  await choose("saved-spot-strategy");
  const writes = () => page.evaluate(start => window.calls.slice(start).filter(call =>
    !["research_pending", "research_datasets", "research_strategies", "research_targets"].includes(call.method)), boundary);
  assert.deepEqual(await writes(), []);
  await submit.click();
  await page.waitForFunction(() => window.tasks.length === 4);
  const sent = await writes();
  assert.deepEqual(sent.map(call => call.method), ["research_reserve", "research_submit"]);
  assert.deepEqual(sent[0].args.submit, sent[1].args.submit);
  assert.deepEqual(sent[1].args.submit.datasets, [{dataset_id:"second-book", alias:"book", sha256:"3".repeat(64)}]);
  assert.equal(sent[1].args.submit.strategy_ref, "4".repeat(64));
  assert.equal(sent[1].args.submit.target_id, "saved-spot-target");
  assert.match(sent[1].args.commandId, /^desk-0+67$/);
  assert.match(await page.evaluate(() => window.tasks.at(-1)), /^task-0+67$/);
  await page.evaluate(() => { window.emptyCatalog = true; });
  await page.getByRole("radio", {name:"Packaged example"}).click();
  await page.getByRole("radio", {name:"Custom"}).click();
  await page.getByText("No registered datasets.").waitFor();
  assert.equal(await button("Retry").count(), 0);
  console.log("PASS genuine empty dataset catalog has no error or retry");
  assert.deepEqual(errors, []);
  console.log("PASS registered Spot selection, missing checksum, invalidated strategy and one exact submission without registration");
  console.log("PASS unsupported snapshot reason and original one-point window through React submission");
  console.log("PASS pending handle visible before delayed dispatch, no premature lookup and verified UNSENT");
  console.log("PASS oversized replacement, same-name edit, alias edit, late replies and pre-dispatch revision");
  console.log("PASS one tracked submission, simulated host timeout and original-command recovery");
} finally {
  await browser.close();
}
