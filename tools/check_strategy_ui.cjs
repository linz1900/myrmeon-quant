/* Offline browser checks for the strategy workspace and contract monitor.
 * All IPC is synthetic. No desktop profile, local API, service or venue is used.
 */
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { createRequire } = require("node:module");
const { chromium } = require("playwright");

const ROOT = path.resolve(__dirname, "..");
const DESKTOP = path.join(ROOT, "desktop");
const esbuild = createRequire(require.resolve("vite", { paths: [DESKTOP] }))("esbuild");
const ENTRY_FILE = path.join(__dirname, "fixtures", "strategy_ui_entry.tsx");

function bundle(withCss) {
  const built = esbuild.buildSync({
    entryPoints: [ENTRY_FILE],
    bundle: true,
    write: false,
    outdir: "out",
    format: "iife",
    jsx: "automatic",
    nodePaths: [path.join(DESKTOP, "node_modules")],
    define: { "process.env.NODE_ENV": '"production"' },
    loader: withCss ? { ".png": "empty", ".svg": "empty" } : { ".png": "empty", ".svg": "empty", ".css": "empty" },
  });
  const js = built.outputFiles.find(file => file.path.endsWith(".js"));
  const css = built.outputFiles.filter(file => file.path.endsWith(".css")).map(file => file.text).join("\n");
  return { js: js.text, css };
}

const built = bundle(false);
const tests = [];
const test = (name, fn) => tests.push({ name, fn });
const button = (page, name) => page.getByRole("button", { name, exact: true });
const tab = page => page.locator(".strategy-tab:not([hidden])");

async function openPage(browser, { theme = "dark", width = 1440, height = 1000 } = {}) {
  const page = await browser.newPage({ viewport: { width, height } });
  const errors = [];
  page.on("pageerror", error => errors.push(String(error)));
  await page.route("**/*", route => route.request().isNavigationRequest()
    ? route.fulfill({ contentType: "text/html", body: '<!doctype html><html data-theme="' + theme + '"><head><meta charset="utf-8"></head><body><div id="root"></div></body></html>' })
    : route.abort());
  await page.goto("https://fixture.invalid/");
  await page.addScriptTag({ content: built.js });
  page.checkErrors = () => assert.deepEqual(errors, []);
  return page;
}

const PY_DIGEST = "a".repeat(64);
const pythonContract = (account = "ETH") => JSON.stringify({
  schema: "myrmeon-manual-contract/1",
  account,
  strategy: {
    manifest: { strategy_id: "five_shares" },
    program: { rules: [{ action: { kind: "CUSTOM_STRATEGY", language: "PYTHON", name: "five_shares", source_sha256: PY_DIGEST } }] },
  },
  execution: { venue: "binance", product: "SPOT", instrument: "ETHUSDT" },
}, null, 2);
const RID = "1".repeat(64);

test("proposal tab isolation and independent import draft", async page => {
  const contract = pythonContract();
  await page.evaluate(({ contract, rid }) => {
    window.testState.importFilename = "import_only.py";
    window.testState.proposalRows = [{ id: rid, received: 1797900000 }];
    window.testState.proposals = { [rid]: { principal: "agent-review", contract: JSON.parse(contract) } };
    window.renderManual("import");
  }, { contract, rid: RID });
  await tab(page).locator("summary").filter({ hasText: "Paste contract JSON" }).click();
  await tab(page).getByLabel("Contract JSON").fill(contract);
  await tab(page).getByRole("button", { name: "Select Python file", exact: true }).click();
  await tab(page).getByText("import_only.py", { exact: true }).waitFor({ state: "visible" });
  await tab(page).getByText("Verified", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.importCalls.length), 1);

  await button(page, "Agent proposals").click();
  await page.getByText("Pending proposals", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Open draft").click();
  await page.getByText("Agent proposal · draft only", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await button(page, "Agent proposals").getAttribute("aria-pressed"), "true", "opening a proposal stays on Agent proposals");
  assert.equal(await button(page, "Import Strategy").getAttribute("aria-pressed"), "false");
  await tab(page).locator(".strategy-file").getByText("No file selected", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await tab(page).getByText("Verified", { exact: true }).count(), 0, "import verification does not leak into a proposal");
  assert.equal(await page.evaluate(() => window.testState.reviewCalls), 0, "opening never reviews or submits");
  await page.evaluate(() => { window.testState.importFilename = "proposal_only.py"; });
  await tab(page).getByRole("button", { name: "Select Python file", exact: true }).click();
  await tab(page).getByText("proposal_only.py", { exact: true }).waitFor({ state: "visible" });

  await button(page, "Import Strategy").click();
  await tab(page).getByText("import_only.py", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await tab(page).getByLabel("Contract JSON").inputValue(), contract, "import draft survives the tab switch");
  await button(page, "Agent proposals").click();
  await page.getByText("Agent proposal · draft only", { exact: true }).waitFor({ state: "visible" });
  await tab(page).getByText("proposal_only.py", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.reviewCalls), 0);
  assert.equal(await page.evaluate(() => window.testState.confirmCalls), 0);
  await tab(page).getByRole("button", { name: "← Back to proposals", exact: true }).click();
  await page.getByText("Pending proposals", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Import Strategy").click();
  await tab(page).getByText("import_only.py", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await tab(page).getByLabel("Contract JSON").inputValue(), contract);
  page.checkErrors();
});

test("component file states: cancel, mismatch, failure, replace and remove", async page => {
  const contract = pythonContract();
  await page.evaluate(contract => window.renderManual("import"), contract);
  await tab(page).locator("summary").filter({ hasText: "Paste contract JSON" }).click();
  const editor = tab(page).getByLabel("Contract JSON");
  await editor.fill(contract);
  const file = tab(page).locator(".strategy-file");
  await file.getByText("No file selected", { exact: true }).waitFor({ state: "visible" });

  await page.evaluate(() => { window.testState.importMode = "cancel"; });
  await file.getByRole("button", { name: "Select Python file", exact: true }).click();
  await file.getByText("Selection cancelled. No file attached.", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await file.getByText("Verified", { exact: true }).count(), 0);

  await page.evaluate(() => { window.testState.importMode = "mismatch"; });
  await file.getByRole("button", { name: "Select Python file", exact: true }).click();
  await file.getByText("This file does not match the contract.", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Review strategy").click();
  await page.getByText("Select and verify the strategy file before reviewing.", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.reviewCalls), 0, "unselected file cannot reuse a cached file");

  await page.evaluate(() => { window.testState.importMode = "failed"; });
  await file.getByRole("button", { name: "Select Python file", exact: true }).click();
  await file.getByText("Could not read the selected file.", { exact: true }).waitFor({ state: "visible" });
  await file.getByText("Permission denied", { exact: false }).waitFor({ state: "visible" });

  await page.evaluate(() => { window.testState.importMode = "success"; window.testState.importFilename = "original_five.py"; });
  await file.getByRole("button", { name: "Select Python file", exact: true }).click();
  await file.getByText("original_five.py", { exact: true }).waitFor({ state: "visible" });
  await file.getByText("Verified", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await file.locator(".strategy-file-check").isVisible(), true);
  assert.equal(await file.getByRole("button", { name: "Replace", exact: true }).isVisible(), true);
  assert.equal(await file.getByRole("button", { name: "Remove", exact: true }).isVisible(), true);
  assert.equal(await file.getByText("five_shares", { exact: true }).count(), 0, "action name is not shown as filename");

  await page.evaluate(() => { window.testState.importMode = "cancel"; });
  await file.getByRole("button", { name: "Replace", exact: true }).click();
  await file.getByText("Selection cancelled. No file attached.", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await file.getByText("Verified", { exact: true }).count(), 0, "a cancelled replace does not retain success");

  await page.evaluate(() => { window.testState.importMode = "success"; window.testState.importFilename = "replacement_five.py"; });
  await file.getByRole("button", { name: "Select Python file", exact: true }).click();
  await file.getByText("replacement_five.py", { exact: true }).waitFor({ state: "visible" });
  await page.evaluate(() => { window.testState.importMode = "mismatch"; });
  await file.getByRole("button", { name: "Replace", exact: true }).click();
  await file.getByText("This file does not match the contract.", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await file.getByText("Verified", { exact: true }).count(), 0, "a mismatched replacement clears the previous success");
  await page.evaluate(() => { window.testState.importMode = "success"; });
  await file.getByRole("button", { name: "Select Python file", exact: true }).click();
  await file.getByText("replacement_five.py", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Review strategy").click();
  await tab(page).getByText("Synthetic review summary", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await editor.isDisabled(), true);
  await file.getByRole("button", { name: "Remove", exact: true }).click();
  await file.getByText("No file selected", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await tab(page).getByText("Synthetic review summary", { exact: true }).count(), 0);
  assert.equal(await editor.inputValue(), contract, "remove preserves the contract JSON");
  assert.equal(await page.evaluate(() => window.testState.reviewCalls), 1);
  await button(page, "Review strategy").click();
  await page.getByText("Select and verify the strategy file before reviewing.", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.reviewCalls), 1, "no cached-file reuse after removal");
  page.checkErrors();
});

test("stale import callback cannot attach to another proposal", async page => {
  const first = "B".repeat(64), second = "C".repeat(64);
  await page.evaluate(({ first, second, contract }) => {
    window.testState.proposalRows = [{ id: first, received: 1797900000 }, { id: second, received: 1797899900 }];
    window.testState.proposals = { [first]: { principal: "agent-one", contract: JSON.parse(contract) }, [second]: { principal: "agent-two", contract: JSON.parse(contract) } };
    window.testState.importMode = "hold";
    window.renderManual("inbox");
  }, { first, second, contract: pythonContract() });
  const rows = page.locator(".proposal-inbox > div:has(code)");
  await rows.first().getByRole("button", { name: "Open draft", exact: true }).click();
  await page.getByText("Agent proposal · draft only", { exact: true }).waitFor({ state: "visible" });
  await tab(page).getByRole("button", { name: "Select Python file", exact: true }).click();
  const digest = await page.evaluate(() => window.testState.importCalls[0].digest);
  await tab(page).getByRole("button", { name: "← Back to proposals", exact: true }).click();
  await rows.nth(1).getByRole("button", { name: "Open draft", exact: true }).click();
  await page.getByText("Agent proposal · draft only", { exact: true }).waitFor({ state: "visible" });
  await page.evaluate(({ digest }) => window.testState.pendingImport.resolve({ imported: true, digest, filename: "first_only.py" }), { digest });
  await page.waitForTimeout(100);
  assert.equal(await tab(page).getByText("first_only.py", { exact: true }).count(), 0, "old import response is not shown on the new proposal");
  assert.equal(await tab(page).locator(".strategy-file").getByText("No file selected", { exact: true }).isVisible(), true);
  assert.equal(await tab(page).locator(".strategy-proposal-bar").getByText("agent-two", { exact: true }).isVisible(), true);
  page.checkErrors();
});

test("proposal transfers positions without a cash prompt", async page => {
  const transfer = {sources: [{source:"desk-tickets", quantity:"10"}, {source:"old", quantity:"5"}]};
  const contract = {...JSON.parse(pythonContract()), position_transfer:transfer};
  await page.evaluate(({contract, rid}) => {
    window.testState.proposalRows = [{id:rid, received:1797900000}];
    window.testState.proposals = {[rid]:{principal:"agent-review",contract}};
    window.testState.reviewResponses = [
      {id:"review", review_sha256:"digest", summary:"Renew grant · Manual 10 + old 5", status:"REVIEW_REQUIRED", initial_funding:true, desk_activation:true},
    ];
    window.renderManual("inbox");
  }, {contract, rid:RID});
  await button(page, "Open draft").click();
  await tab(page).locator(".strategy-file").getByRole("button", {name:"Select Python file",exact:true}).click();
  await tab(page).getByText("five_shares.py", {exact:true}).waitFor({state:"visible"});
  for (const [label, amount] of [["Manual","10"], ["old","5"], ["Total quantity","15"], ["Additional cash","0"]]) {
    assert.equal(await tab(page).locator("dt").filter({hasText:label}).locator("..").locator("dd").innerText(),amount);
  }
  await button(page,"Review strategy").click();
  await button(page,"Transfer positions and start strategy").waitFor({state:"visible"});
  assert.equal(await button(page,"Agent proposals").getAttribute("aria-pressed"),"true");
  const calls = await page.evaluate(() => window.testCalls.filter(row => row.name === "manual_live_review"));
  assert.deepEqual(calls[0].args.intent.position_transfer,transfer);
  assert.equal(calls[0].args.intent.initial_allocation,undefined);
  assert.equal(await page.evaluate(() => window.testState.confirmCalls),0);
});

test("proposal review, funding review, confirmation and result stay in Agent proposals", async page => {
  const contract = pythonContract("ETH");
  await page.evaluate(({ contract, rid }) => {
    window.testState.proposalRows = [{ id: rid, received: 1797900000 }];
    window.testState.proposals = { [rid]: { principal: "agent-review", contract: JSON.parse(contract) } };
    window.testState.reviewResponses = [
      { funding_required: true, asset: "USDC", available: "100", summary: "Initial funding required", status: "FUNDING_REQUIRED" },
      { id: "funded-review", review_sha256: "funded-sha", summary: "Reviewed funded strategy", status: "REVIEW_REQUIRED", initial_funding: true, desk_activation: true },
    ];
    window.testState.holdConfirm = true;
    window.renderManual("inbox");
  }, { contract, rid: RID });
  await button(page, "Open draft").click();
  await page.getByText("Agent proposal · draft only", { exact: true }).waitFor({ state: "visible" });
  await tab(page).locator(".strategy-file").getByRole("button", { name: "Select Python file", exact: true }).click();
  await tab(page).getByText("five_shares.py", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Review strategy").click();
  await page.getByText("Initial funding required", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await button(page, "Agent proposals").getAttribute("aria-pressed"), "true");
  await page.getByLabel("Initial transfer amount (USDC)").fill("25");
  await button(page, "Review transfer and activation").click();
  await page.getByText("Reviewed funded strategy", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await button(page, "Confirm transfer and start live trading").isVisible(), true);
  const review = await page.evaluate(() => window.testCalls.filter(row => row.name === "manual_live_review").map(row => row.args));
  assert.equal(review.length, 2);
  assert.equal(review[1].intent.initial_allocation, "25");
  assert.equal(review[1].account, "ETH");

  await button(page, "Confirm transfer and start live trading").click();
  await page.waitForFunction(() => !!window.testState.pendingConfirm);
  assert.equal(await button(page, "Agent proposals").getAttribute("aria-pressed"), "true");
  await button(page, "Import Strategy").click();
  await tab(page).getByText("No contract loaded", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.confirmCalls), 1);
  assert.equal(await tab(page).locator(".strategy-receipt").count(), 0, "in-flight confirmation is not rendered in Import Strategy");
  await button(page, "Agent proposals").click();
  await page.getByText("Agent proposal · draft only", { exact: true }).waitFor({ state: "visible" });
  await page.evaluate(() => window.testState.pendingConfirm.resolve({ status: "CONTRACT_COMMITTED", execution_id: "exec-funded" }));
  await page.getByText("Submission receipt", { exact: true }).waitFor({ state: "visible" });
  await tab(page).getByText("funded-review", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.getByText("Agent proposal · draft only", { exact: true }).isVisible(), true);
  assert.equal(await button(page, "Agent proposals").getAttribute("aria-pressed"), "true");
  assert.equal(await page.evaluate(() => window.testState.confirmCalls), 1);
  await button(page, "Import Strategy").click();
  await tab(page).getByText("No contract loaded", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Agent proposals").click();
  await tab(page).getByText("Submission receipt", { exact: true }).waitFor({ state: "visible" });
  await tab(page).getByRole("button", { name: "← Back to proposals", exact: true }).click();
  await page.getByText("Pending proposals", { exact: true }).waitFor({ state: "visible" });
  page.checkErrors();
});

test("operation proposal stays in Agent proposals and remains read-only until confirmation", async page => {
  const op = { schema: "myrmeon-operation-proposal/1", operation: "REDUCE_ONLY", id: "a".repeat(32), revision: "b".repeat(64) };
  await page.evaluate(({ op, rid }) => {
    window.testState.proposalRows = [{ id: rid, received: 1797900000 }];
    window.testState.proposals = { [rid]: { principal: "agent-change", contract: op } };
    window.testState.statuses[op.id] = { id: op.id, account: "ETH", strategy: "five_shares", revision: op.revision, restored: true, stopped: false, reducing: false, reduction_durable: false, draining: false, exit_supported: false, lease_active: true, send_control: "AUTHORIZED", continuous: true, venue: "binance", instrument: "ETHUSDT", outcome: "", expires_at: "2030-01-01T00:00:00Z", observed_at_ns: String(Date.now() * 1e6), orders: [], positions: null, position_count: 0, balances: null, orders_state: "CLEAR", economic_state: "CLEAR", unknown_count: 0, durable_prefix: "0", journal_blocked: false, attempts: 0, exit_phase: "IDLE" };
    window.renderManual("inbox");
  }, { op, rid: RID });
  await button(page, "Open draft").click();
  await page.getByRole("heading", { name: "Agent action proposal", exact: true }).waitFor({ state: "visible" });
  await page.getByText("Agent proposal awaiting your confirmation", { exact: false }).waitFor({ state: "visible" });
  assert.equal(await button(page, "Agent proposals").getAttribute("aria-pressed"), "true");
  assert.equal(await page.evaluate(() => window.testState.mutations.length), 0);
  await button(page, "Confirm Stop opening").waitFor({ state: "visible" });
  await tab(page).getByRole("button", { name: "← Back to proposals", exact: true }).click();
  await page.getByText("Pending proposals", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.mutations.length), 0);
  page.checkErrors();
});

test("account change drops old account callbacks and drafts", async page => {
  const contract = pythonContract("ETH");
  await page.evaluate(({ contract, rid }) => {
    window.testState.holdReview = true;
    window.testState.proposalRows = [{ id: rid, received: 1797900000 }];
    window.testState.proposals = { [rid]: { principal: "agent-review", contract: JSON.parse(contract) } };
    window.renderManual("import");
  }, { contract, rid: RID });
  await tab(page).locator("summary").filter({ hasText: "Paste contract JSON" }).click();
  await tab(page).getByLabel("Contract JSON").fill(contract);
  await tab(page).getByRole("button", { name: "Select Python file", exact: true }).click();
  await tab(page).getByText("Verified", { exact: true }).waitFor({ state: "visible" });
  await button(page, "Review strategy").click();
  await page.waitForFunction(() => !!window.testState.pendingReview);
  const account = page.locator(".personal-account-bar select");
  await account.selectOption("BTC");
  await page.waitForFunction(() => document.querySelector(".personal-account-bar select").value === "BTC");
  await page.evaluate(() => window.testState.pendingReview.resolve({ id: "eth-review", review_sha256: "old", summary: "Old ETH review", status: "REVIEW_REQUIRED" }));
  await page.waitForTimeout(80);
  assert.equal(await tab(page).getByText("Old ETH review", { exact: true }).count(), 0, "old account review is ignored");
  await tab(page).getByText("No contract loaded", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await tab(page).getByLabel("Contract JSON").inputValue(), "", "old account draft is cleared on account change");
  await button(page, "Agent proposals").click();
  await page.getByText("Pending proposals", { exact: true }).waitFor({ state: "visible" });
  page.checkErrors();
});

test("import verification is visible while pending and resolves in the same draft", async page => {
  const contract = pythonContract();
  await page.evaluate(contract => {
    window.testState.importMode = "hold";
    window.renderManual("import");
  }, contract);
  await tab(page).locator("summary").filter({ hasText: "Paste contract JSON" }).click();
  await tab(page).getByLabel("Contract JSON").fill(contract);
  await tab(page).getByRole("button", { name: "Select Python file", exact: true }).click();
  await tab(page).locator(".strategy-file").getByText("Verifying file…", { exact: true }).waitFor({ state: "visible" });
  await page.waitForFunction(() => !!window.testState.pendingImport);
  await page.evaluate(() => { const call = window.testState.importCalls[0]; window.testState.pendingImport.resolve({ imported: true, digest: call.digest, filename: "late_five.py" }); });
  await tab(page).getByText("late_five.py", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await tab(page).getByText("Verified", { exact: true }).isVisible(), true);
  page.checkErrors();
});

const baseStatus = (id, account, strategy, extra = {}) => ({
  id, account, strategy, revision: "rev-" + id.slice(0, 4), restored: true, stopped: false,
  stop_durable: null, reducing: false, reduction_durable: false, draining: false,
  exit_supported: true, lease_active: true, send_control: "AUTHORIZED", continuous: true,
  venue: "binance", product: "SPOT", instrument: "ETHUSDT", outcome: "", expires_at: "2030-01-01T00:00:00Z",
  observed_at_ns: String(Date.now() * 1e6), orders: [], positions: null, position_count: 0, balances: null,
  orders_state: "CLEAR", economic_state: "CLEAR", unknown_count: 0, durable_prefix: "10",
  journal_blocked: false, attempts: 0, exit_phase: "IDLE", additional_book: true, ...extra,
});
const receipt = (id, account, strategy, submitted, extra = {}) => ({
  id, account, strategy, submitted, receipt: "CONTRACT_COMMITTED", updated: submitted,
  venue: "binance", product: "SPOT", instrument: "ETHUSDT", market: "ETHUSDT", outcome: "",
  kind: "CONTINUOUS", contract_id: "desk-" + id, allocation_id: "book-" + id,
  expires_at: "2030-01-01T00:00:00Z", ...extra,
});

test("monitor shows current states, book-level P&L, shared-book caution and old receipts", async page => {
  const now = Math.floor(Date.now() / 1000);
  const r1 = receipt("1".repeat(32), "ETH", "alpha", now - 3600, { allocation_id: "book-alpha" });
  const r2 = receipt("2".repeat(32), "ETH", "beta", now - 2400, {
    allocation_id: "book-beta", venue: "polymarket", product: "PREDICTION_CLAIM",
    instrument: "pm.beta", market: "1357397", outcome: "Yes",
  });
  const r3 = receipt("3".repeat(32), "ETH", "gamma", now - 1800, { allocation_id: "book-gamma" });
  const r4 = receipt("4".repeat(32), "ETH", "delta", now - 1200, { allocation_id: "book-delta" });
  const old = receipt("5".repeat(32), "ETH", "alpha", now - 7200, { allocation_id: "book-alpha", contract_id: "desk-old-alpha" });
  await page.evaluate(({ statuses, receipts, now }) => {
    Object.assign(window.testState, {
      receipts, statuses, views: { ETH: {
        environment: "live", account_id: "ETH", revision: "1", observed_at_ms: now * 1000, stage: "READY",
        allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "1000",
        allocatable: "100", loss: null, in_transit: null, strategies: ["alpha", "beta", "gamma", "delta"], tasks: ["desk"],
        books: [
          { allocation_id: "book-alpha", strategy_id: "alpha", task_id: "desk", profit: "42.5", unrealized_profit: "1.25", initial_principal: "500", free: "100", principal: "500", committed: "500", quote_realized_net: "42.5", surplus: "42.5", loss: null, deployed: "500", net_inflow: "500", allowed_actions: [], blocked_reasons: [] },
          { allocation_id: "book-beta", strategy_id: "beta", task_id: "desk", profit: "-7.25", unrealized_profit: null, initial_principal: "300", free: "0", principal: "300", committed: "300", quote_realized_net: "-7.25", surplus: "-7.25", loss: "0", deployed: "300", net_inflow: "300", allowed_actions: [], blocked_reasons: [] },
          { allocation_id: "book-gamma", strategy_id: "gamma", task_id: "desk", profit: null, unrealized_profit: null, initial_principal: "200", free: "200", principal: "0", committed: "0", quote_realized_net: "8", surplus: null, loss: null, deployed: "0", net_inflow: "0", allowed_actions: [], blocked_reasons: [] },
          { allocation_id: "book-delta", strategy_id: "delta", task_id: "desk", profit: "0", unrealized_profit: "0", initial_principal: "100", free: "100", principal: "0", committed: "0", quote_realized_net: "0", surplus: "0", loss: null, deployed: "0", net_inflow: "0", allowed_actions: [], blocked_reasons: [] },
        ],
      } },
    });
    window.renderMonitor({ account: "ETH", accountLabel: "Main ETH" });
  }, { statuses: {
    [r1.id]: baseStatus(r1.id, "ETH", "alpha"),
    [r2.id]: baseStatus(r2.id, "ETH", "beta", { stopped: true, stop_durable: true, lease_active: false, send_control: "PARENT_STOP" }),
    [r3.id]: baseStatus(r3.id, "ETH", "gamma", { restored: false }),
    [r4.id]: baseStatus(r4.id, "ETH", "delta", { draining: true, exit_phase: "EXIT_SUBMITTED" }),
  }, receipts: [r1, r2, r3, r4, old], now });
  const cards = page.locator(".monitor-card");
  await cards.first().waitFor({ state: "visible" });
  const alpha = cards.filter({ has: page.locator("h3", { hasText: "alpha" }) });
  await alpha.getByText("Running", { exact: true }).waitFor({ state: "visible" });
  await alpha.getByText("42.5", { exact: false }).first().waitFor({ state: "visible" });
  await alpha.getByText("Unrealized 1.25 USDC", { exact: false }).waitFor({ state: "visible" });
  await alpha.getByText("Shared book · 2 contracts", { exact: true }).waitFor({ state: "visible" });
  const beta = cards.filter({ has: page.locator("h3", { hasText: "beta" }) });
  await beta.getByText("Stopped", { exact: true }).waitFor({ state: "visible" });
  await beta.getByText("Polymarket · 1357397 · Yes", { exact: true }).waitFor({ state: "visible" });
  await beta.getByText("-7.25", { exact: false }).first().waitFor({ state: "visible" });
  const gamma = cards.filter({ has: page.locator("h3", { hasText: "gamma" }) });
  await gamma.getByText("Pending", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await gamma.locator(".monitor-pnl-value").innerText(), "—", "missing P&L is not zero");
  await gamma.getByText("Net profit is unavailable", { exact: false }).waitFor({ state: "visible" });
  const delta = cards.filter({ has: page.locator("h3", { hasText: "delta" }) });
  await delta.getByText("Pending", { exact: true }).waitFor({ state: "visible" });
  assert.ok((await delta.locator(".monitor-pnl-value").innerText()).startsWith("0 USDC"), "an observed zero stays zero");
  assert.equal(await page.locator(".monitor-pnl-value", { hasText: "42.5" }).count(), 1, "reused book P&L appears once");
  const statusCalls = await page.evaluate(() => window.testCalls.filter(row => row.name === "manual_live_contract" && row.args.request?.operation === "STATUS").map(row => row.args.request.id));
  assert.deepEqual(statusCalls.sort(), [r1.id, r2.id, r3.id, r4.id].sort(), "only current book-linked contracts are queried");
  assert.equal(await cards.count(), 4, "old same-book receipt folds into its strategy card");
  await alpha.locator(".monitor-card-details > summary").click();
  await alpha.getByText(old.id.slice(0, 12), { exact: true }).waitFor({ state: "visible" });
  assert.equal(await alpha.getByText("Original receipts", { exact: true }).isVisible(), true);
  page.checkErrors();
});

test("monitor never turns a failed refresh into current profit and shows last verified time", async page => {
  const now = Math.floor(Date.now() / 1000);
  const r1 = receipt("a".repeat(32), "ETH", "saved", now - 3600, { allocation_id: "book-saved" });
  const status = baseStatus(r1.id, "ETH", "saved");
  await page.evaluate(({ rid, r, now, status }) => {
    Object.assign(window.testState, {
      receipts: [r], statuses: { [rid]: status },
      views: { ETH: { environment: "live", account_id: "ETH", revision: "1", observed_at_ms: now * 1000, stage: "READY",
        allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "100",
        allocatable: "100", loss: null, in_transit: null, strategies: ["saved"], tasks: ["desk"],
        books: [{ allocation_id: "book-saved", strategy_id: "saved", task_id: "desk", profit: "12.75", unrealized_profit: null, initial_principal: "100", free: "112", principal: "100", committed: "100", quote_realized_net: "12.75", surplus: "12.75", loss: null, deployed: "100", net_inflow: "100", allowed_actions: [], blocked_reasons: [] }] } },
    });
    window.renderMonitor({ account: "ETH" });
  }, { rid: r1.id, r: r1, now, status });
  await page.locator(".monitor-state.running").waitFor({ state: "visible" });
  await page.locator(".monitor-pnl-value.gain").waitFor({ state: "visible" });
  await page.evaluate(() => { window.testState.views.ETH.__error = "Funding snapshot unavailable"; });
  await button(page, "Refresh").click();
  await page.getByText("Funding and P&L unavailable:", { exact: false }).waitFor({ state: "visible" });
  await page.locator(".monitor-pnl-value.unavailable").waitFor({ state: "visible" });
  assert.equal(await page.locator(".monitor-pnl-value.gain").count(), 0);
  assert.equal(await page.getByText("12.75", { exact: false }).count(), 0);
  await page.getByText("last verified", { exact: false }).first().waitFor({ state: "visible" });
  await page.evaluate(() => { delete window.testState.views.ETH.__error; window.testState.views.ETH.stage = "STALE"; });
  await button(page, "Refresh").click();
  await page.getByText("The account funding snapshot is not verified.", { exact: false }).waitFor({ state: "visible" });
  assert.equal(await page.locator(".monitor-pnl-value.unavailable").count(), 1);
  page.checkErrors();
});

test("monitor scopes by account and keeps other accounts and manual orders accessible", async page => {
  const now = Math.floor(Date.now() / 1000);
  const own = receipt("a".repeat(32), "ETH", "alpha", now - 3600, { allocation_id: "book-alpha" });
  const foreign = receipt("b".repeat(32), "BTC", "bitcoin_only", now - 3000, { allocation_id: "book-btc" });
  const manual = receipt("c".repeat(32), "ETH", "manual-order", now - 2000, { kind: "SINGLE_EXECUTION", allocation_id: "desk-tickets", strategy: "manual-order" });
  const legacy = receipt("d".repeat(32), undefined, "legacy", now - 8000, { allocation_id: "book-old" });
  delete legacy.account;
  const status = baseStatus(own.id, "ETH", "alpha");
  await page.evaluate(({ r, receipts, status }) => {
    Object.assign(window.testState, {
      receipts,
      statuses: { [r.id]: status },
      views: { ETH: { environment: "live", account_id: "ETH", revision: "1", observed_at_ms: Date.now(), stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "100", allocatable: "100", loss: null, in_transit: null, strategies: ["alpha"], tasks: ["desk"], books: [{ allocation_id: "book-alpha", strategy_id: "alpha", task_id: "desk", profit: "5", unrealized_profit: null, initial_principal: "100", free: "100", principal: "100", committed: "100", quote_realized_net: "5", surplus: "5", loss: null, deployed: "100", net_inflow: "100", allowed_actions: [], blocked_reasons: [] }] } },
    });
    window.renderMonitor({ account: "ETH" });
  }, { r: own, receipts: [own, foreign, manual, legacy], status });
  await page.locator(".monitor-state.running").waitFor({ state: "visible" });
  assert.equal(await page.locator(".monitor-card").count(), 1);
  assert.equal(await page.locator(".monitor-grid").getByText("bitcoin_only", { exact: false }).count(), 0, "other account is not in the scoped cards");
  const other = page.locator(".monitor-history");
  await other.locator("summary").click();
  await other.getByText("bitcoin_only", { exact: true }).waitFor({ state: "visible" });
  await other.getByText("manual-order", { exact: true }).waitFor({ state: "visible" });
  await other.getByText("legacy", { exact: true }).waitFor({ state: "visible" });
  await other.getByText("Account not recorded", { exact: true }).waitFor({ state: "visible" });
  const statusIds = await page.evaluate(() => window.testCalls.filter(row => row.name === "manual_live_contract" && row.args.request?.operation === "STATUS").map(row => row.args.request.id));
  assert.deepEqual(statusIds, [own.id], "other accounts and historical receipts are not polled");
  page.checkErrors();
});

test("manage exposes exit controls and an explicit single confirmation", async page => {
  const now = Math.floor(Date.now() / 1000);
  const r = receipt("d".repeat(32), "ETH", "managed", now - 3600, { allocation_id: "book-managed" });
  const status = baseStatus(r.id, "ETH", "managed", { orders: [], positions: null });
  await page.evaluate(({ r, status }) => {
    Object.assign(window.testState, {
      receipts: [r], statuses: { [r.id]: status },
      views: { ETH: { environment: "live", account_id: "ETH", revision: "1", observed_at_ms: Date.now(), stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "100", allocatable: "100", loss: null, in_transit: null, strategies: ["managed"], tasks: ["desk"], books: [{ allocation_id: "book-managed", strategy_id: "managed", task_id: "desk", profit: "0", unrealized_profit: null, initial_principal: "100", free: "100", principal: "100", committed: "100", quote_realized_net: "0", surplus: "0", loss: null, deployed: "100", net_inflow: "100", allowed_actions: [], blocked_reasons: [] }] } },
    });
    window.renderMonitor({ account: "ETH" });
  }, { r, status });
  await page.locator(".monitor-manage").click();
  const controls = page.getByRole("region", { name: "Contract controls", exact: true });
  await controls.waitFor({ state: "visible" });
  for (const name of ["Stop this strategy", "Stop opening", "Exit and stop", "Emergency account stop", "Refresh contract"]) {
    await controls.getByRole("button", { name, exact: true }).waitFor({ state: "visible" });
  }
  assert.equal(await page.evaluate(() => window.testState.mutations.length), 0);
  await controls.getByRole("button", { name: "Stop this strategy", exact: true }).click();
  await controls.getByText("Stop sends for this strategy. Working orders and positions remain.", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.evaluate(() => window.testState.mutations.length), 0, "opening a confirmation sends no request");
  await controls.getByRole("button", { name: "Confirm Stop this strategy", exact: true }).click();
  await page.waitForFunction(() => window.testState.mutations.some(row => row.request.operation === "STOP_STRATEGY"));
  const sent = await page.evaluate(() => window.testState.mutations.find(row => row.request.operation === "STOP_STRATEGY"));
  assert.equal(sent.id, r.id);
  assert.equal(sent.request.revision, status.revision);
  page.checkErrors();
});

test("stale status observation is labelled unknown with its last verified state", async page => {
  const now = Math.floor(Date.now() / 1000);
  const r = receipt("e".repeat(32), "ETH", "flaky", now - 3600, { allocation_id: "book-flaky" });
  await page.evaluate(({ r, status }) => {
    Object.assign(window.testState, {
      receipts: [r], statuses: { [r.id]: status },
      views: { ETH: { environment: "live", account_id: "ETH", revision: "1", observed_at_ms: Date.now(), stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "100", allocatable: "100", loss: null, in_transit: null, strategies: ["flaky"], tasks: ["desk"], books: [{ allocation_id: "book-flaky", strategy_id: "flaky", task_id: "desk", profit: "3.2", unrealized_profit: null, initial_principal: "100", free: "100", principal: "100", committed: "100", quote_realized_net: "3.2", surplus: "3.2", loss: null, deployed: "100", net_inflow: "100", allowed_actions: [], blocked_reasons: [] }] } },
    });
    window.renderMonitor({ account: "ETH" });
  }, { r, status: baseStatus(r.id, "ETH", "flaky") });
  await page.locator(".monitor-state.running").waitFor({ state: "visible" });
  await page.evaluate(id => { window.testState.statusErrors[id] = "Operator status unavailable"; }, r.id);
  await button(page, "Refresh").click();
  await page.locator(".monitor-state.unknown").waitFor({ state: "visible" });
  await page.getByText("Operator status unavailable", { exact: true }).waitFor({ state: "visible" });
  await page.getByText("Last verified", { exact: false }).first().waitFor({ state: "visible" });
  page.checkErrors();
});

test("strategy monitor makes no history scans or per-row timer polling", async page => {
  const now = Math.floor(Date.now() / 1000);
  const rows = ["1", "2", "3"].map((ch, i) => receipt(ch.repeat(32), "ETH", "s" + i, now - 100 - i, { allocation_id: "book-s" + i }));
  const statuses = Object.fromEntries(rows.map(r => [r.id, baseStatus(r.id, "ETH", r.strategy)]));
  await page.evaluate(({ rows, statuses }) => {
    Object.assign(window.testState, {
      receipts: rows, statuses, views: { ETH: { environment: "live", account_id: "ETH", revision: "1", observed_at_ms: Date.now(), stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "100", allocatable: "100", loss: null, in_transit: null, strategies: rows.map(r => r.strategy), tasks: ["desk"], books: rows.map((r, i) => ({ allocation_id: "book-s" + i, strategy_id: r.strategy, task_id: "desk", profit: "1", unrealized_profit: null, initial_principal: "100", free: "100", principal: "100", committed: "100", quote_realized_net: "1", surplus: "1", loss: null, deployed: "100", net_inflow: "100", allowed_actions: [], blocked_reasons: [] })) } },
    });
    window.renderMonitor({ account: "ETH" });
  }, { rows, statuses });
  await page.waitForFunction(() => document.querySelectorAll(".monitor-state.running").length === 3);
  const first = await page.evaluate(() => window.testCalls.filter(row => row.name === "manual_live_contract").map(row => row.args.request?.operation ?? "list"));
  assert.equal(first.filter(op => op === "STATUS").length, 3);
  assert.equal(first.includes("HISTORY"), false, "no history scan");
  await page.waitForTimeout(600);
  const after = await page.evaluate(() => window.testCalls.filter(row => row.name === "manual_live_contract").map(row => row.args.request?.operation ?? "list"));
  assert.deepEqual(after, first, "no timer-driven status polling");
  page.checkErrors();
});

test("100 strategies are paginated, searchable and only the visible page is status-checked", async page => {
  const now = Math.floor(Date.now() / 1000);
  const rows = Array.from({ length: 100 }, (_, index) => {
    const id = (index + 1).toString(16).padStart(32, "0");
    const strategy = "strategy_" + String(index + 1).padStart(3, "0");
    return {
      receipt: receipt(id, "ETH", strategy, now - 1000 - index, { allocation_id: "book-" + (index + 1) }),
      status: baseStatus(id, "ETH", strategy),
      book: { allocation_id: "book-" + (index + 1), strategy_id: strategy, task_id: "desk", profit: "1", unrealized_profit: null,
        initial_principal: "100", free: "101", principal: "100", committed: "100", quote_realized_net: "1", surplus: "1",
        loss: null, deployed: "100", net_inflow: "100", allowed_actions: [], blocked_reasons: [] },
    };
  });
  await page.evaluate(({ rows, now }) => {
    Object.assign(window.testState, {
      receipts: rows.map(row => row.receipt),
      statuses: Object.fromEntries(rows.map(row => [row.receipt.id, row.status])),
      views: { ETH: { environment: "live", account_id: "ETH", revision: "1", observed_at_ms: now * 1000, stage: "READY",
        allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC", manual_free: "100", managed_principal: "10000",
        allocatable: "100", loss: null, in_transit: null, strategies: rows.map(row => row.book.strategy_id), tasks: ["desk"],
        books: rows.map(row => row.book).reverse() } },
    });
    window.renderMonitor({ account: "ETH" });
  }, { rows, now });
  await page.getByText("Showing 1–4 of 100", { exact: true }).waitFor({ state: "visible" });
  await page.getByText("Page 1 of 25", { exact: true }).waitFor({ state: "visible" });
  await page.waitForFunction(() => document.querySelectorAll(".monitor-card").length === 4
    && document.querySelectorAll(".monitor-state.running").length === 4);
  assert.equal(await page.locator(".monitor-card").count(), 4, "only one page of cards is rendered");
  assert.equal(await page.locator(".monitor-card h3").first().innerText(), "strategy_001", "newest contract is first even when the book list is reversed");
  const firstPageCalls = await page.evaluate(() => window.testCalls
    .filter(row => row.name === "manual_live_contract" && row.args.request?.operation === "STATUS")
    .map(row => row.args.request.id));
  assert.deepEqual(firstPageCalls, rows.slice(0, 4).map(row => row.receipt.id), "only the first page is status-checked on open");
  assert.equal(await button(page, "Previous").isDisabled(), true);
  await button(page, "Next").click();
  await page.getByText("Page 2 of 25", { exact: true }).waitFor({ state: "visible" });
  await page.waitForFunction(() => document.querySelectorAll(".monitor-state.running").length === 4
    && document.querySelector(".monitor-grid")?.textContent?.includes("strategy_005"));
  const secondPageCalls = await page.evaluate(() => window.testCalls
    .filter(row => row.name === "manual_live_contract" && row.args.request?.operation === "STATUS")
    .map(row => row.args.request.id));
  assert.deepEqual(secondPageCalls.slice(4), rows.slice(4, 8).map(row => row.receipt.id), "Next checks only the next page");
  assert.equal(secondPageCalls.length, 8);
  await page.getByLabel("Search strategies").fill("strategy_100");
  await page.getByText("Showing 1–1 of 1", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.locator(".monitor-card").count(), 1);
  await page.locator(".monitor-card").getByText("strategy_100", { exact: true }).waitFor({ state: "visible" });
  await page.waitForFunction(() => document.querySelectorAll(".monitor-state.running").length === 1);
  const searchedCalls = await page.evaluate(() => window.testCalls
    .filter(row => row.name === "manual_live_contract" && row.args.request?.operation === "STATUS")
    .map(row => row.args.request.id));
  assert.equal(searchedCalls.length, 9, "search checks only the matching current-page row");
  assert.equal(searchedCalls.at(-1), rows[99].receipt.id);
  assert.equal(await page.locator(".monitor-pagination").count(), 0);
  await page.locator(".monitor-search").getByRole("button", { name: "Clear", exact: true }).click();
  await page.getByText("Showing 1–4 of 100", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.locator(".monitor-card").count(), 4);
  page.checkErrors();
});

(async () => {
  if (process.argv.includes("--bundle-only")) {
    process.stdout.write(`bundled ${built.js.length} bytes\n`);
    return;
  }
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  let passed = 0;
  try {
    for (const entry of tests) {
      const page = await openPage(browser);
      try {
        await entry.fn(page);
        passed++;
        console.log("PASS", entry.name);
      } catch (error) {
        console.error("FAIL", entry.name);
        try {
          console.error((await page.locator("body").innerText()).slice(0, 3500));
        } catch {}
        throw error;
      } finally {
        await page.close();
      }
    }
  } finally {
    await browser.close();
  }
  console.log(`PASS ${passed}/${tests.length} offline strategy UI checks`);
})().catch(error => { console.error(error); process.exitCode = 1; });
