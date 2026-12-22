/* Render annotated screenshots from the offline UI fixture. No desktop profile or service is used. */
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { createRequire } = require("node:module");
const { chromium } = require("playwright");

const ROOT = path.resolve(__dirname, "..");
const DESKTOP = path.join(ROOT, "desktop");
const OUT = path.resolve(process.argv[2] || path.join(ROOT, "strategy-ui-screens"));
const esbuild = createRequire(require.resolve("vite", { paths: [DESKTOP] }))("esbuild");
const ENTRY = path.join(__dirname, "fixtures", "strategy_ui_entry.tsx");

function bundle() {
  const built = esbuild.buildSync({
    entryPoints: [ENTRY], bundle: true, write: false, outdir: "out", format: "iife", jsx: "automatic",
    define: { "process.env.NODE_ENV": '"production"' },
    loader: { ".png": "empty", ".svg": "empty" }, nodePaths: [path.join(DESKTOP, "node_modules")],
  });
  const js = built.outputFiles.find(file => file.path.endsWith(".js")).text;
  const css = built.outputFiles.filter(file => file.path.endsWith(".css")).map(file => file.text).join("\n");
  return { js, css };
}

const baseStatus = (id, account, strategy, extra = {}) => ({
  id, account, strategy, revision: "rev-" + id.slice(0, 4), restored: true, stopped: false,
  stop_durable: null, reducing: false, reduction_durable: false, draining: false,
  exit_supported: true, lease_active: true, send_control: "AUTHORIZED", continuous: true,
  venue: "binance", product: "SPOT", instrument: "ETHUSDT", outcome: "", expires_at: "2027-01-31T08:00:00+08:00",
  observed_at_ns: String((Date.now() - 7000) * 1e6), orders: [], positions: null, position_count: 0, balances: null,
  orders_state: "CLEAR", economic_state: "CLEAR", unknown_count: 0, durable_prefix: "184",
  journal_blocked: false, attempts: 0, exit_phase: "IDLE", additional_book: true, ...extra,
});
const receipt = (id, strategy, submitted, extra = {}) => ({
  id, account: "ETH", strategy, submitted, receipt: "CONTRACT_COMMITTED",
  venue: "binance", product: "SPOT", instrument: extra.instrument || "ETHUSDT", market: extra.instrument || "ETHUSDT", outcome: "",
  kind: "CONTINUOUS", contract_id: "desk-" + id, allocation_id: "book-" + strategy, expires_at: "2027-01-31T08:00:00+08:00", ...extra,
});
const book = (strategy, extra = {}) => ({
  allocation_id: "book-" + strategy, strategy_id: strategy, task_id: "desk",
  profit: "0", unrealized_profit: null, initial_principal: "100", free: "100", principal: "100",
  committed: "100", quote_realized_net: "0", surplus: "0", loss: null, deployed: "100", net_inflow: "100",
  allowed_actions: [], blocked_reasons: [], ...extra,
});

function monitorFixture() {
  const now = Math.floor(Date.now() / 1000);
  const ids = ["11".repeat(16), "22".repeat(16), "33".repeat(16), "44".repeat(16), "55".repeat(16)];
  const old = receipt(ids[4], "momentum_eth", now - 86400, { contract_id: "desk-old-momentum", instrument: "ETHUSDT" });
  const current = [
    receipt(ids[0], "momentum_eth", now - 5300, { instrument: "ETHUSDT" }),
    receipt(ids[1], "funding_carry", now - 3900, { instrument: "BTCUSDT", market: "BTCUSDT" }),
    receipt(ids[2], "range_grid", now - 2800, { instrument: "ETHUSDT" }),
    receipt(ids[3], "trend_follower", now - 1700, { instrument: "SOLUSDT", market: "SOLUSDT" }),
  ];
  const statuses = {
    [ids[0]]: baseStatus(ids[0], "ETH", "momentum_eth"),
    [ids[1]]: baseStatus(ids[1], "ETH", "funding_carry", { instrument: "BTCUSDT", restored: false }),
    [ids[2]]: baseStatus(ids[2], "ETH", "range_grid", { stopped: true, stop_durable: true, lease_active: false, send_control: "PARENT_STOP" }),
    [ids[3]]: baseStatus(ids[3], "ETH", "trend_follower", { instrument: "SOLUSDT", stopped: true, stop_durable: null }),
  };
  const view = {
    environment: "live", account_id: "ETH", revision: "7", observed_at_ms: (now - 4) * 1000,
    stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC",
    manual_free: "128.40", managed_principal: "1200", allocatable: "128.40", loss: null, in_transit: null,
    strategies: current.map(row => row.strategy), tasks: ["desk"], books: [
      book("momentum_eth", { contract: "desk-" + ids[0], profit: "42.5", unrealized_profit: "1.25", initial_principal: "500", free: "132.5", principal: "500", committed: "500", quote_realized_net: "42.5", surplus: "42.5", deployed: "500", net_inflow: "500" }),
      book("funding_carry", { contract: "desk-" + ids[1], profit: null, unrealized_profit: null, quote_realized_net: "8", initial_principal: "300", free: "198", principal: "300", committed: "300", surplus: null, deployed: "300", net_inflow: "300" }),
      book("range_grid", { contract: "desk-" + ids[2], profit: "-7.25", unrealized_profit: null, initial_principal: "300", free: "292.75", principal: "300", committed: "300", quote_realized_net: "-7.25", surplus: "-7.25", loss: "0", deployed: "300", net_inflow: "300" }),
      book("trend_follower", { contract: "desk-" + ids[3], profit: "3.2", unrealized_profit: null, initial_principal: "100", free: "103.2", principal: "100", committed: "100", quote_realized_net: "3.2", surplus: "3.2", deployed: "100", net_inflow: "100" }),
    ],
  };
  return { receipts: [old, ...current].sort((a, b) => b.submitted - a.submitted), statuses, view };
}

function manyFixture(count = 100) {
  const now = Math.floor(Date.now() / 1000);
  const receipts = [];
  const statuses = {};
  const books = [];
  for (let index = 0; index < count; index += 1) {
    const id = (index + 1).toString(16).padStart(32, "0");
    const strategy = "strategy_" + String(index + 1).padStart(3, "0");
    const prediction = index % 4 === 2;
    const instrument = prediction ? "pm.sample_" + String(index + 1).padStart(3, "0") : index % 3 === 1 ? "BTCUSDT" : "ETHUSDT";
    const market = prediction ? String(1357400 + index) : instrument;
    const outcome = prediction ? (index % 8 === 2 ? "Yes" : "No") : "";
    const record = receipt(id, strategy, now - 7200 - index * 137, {
      venue: prediction ? "polymarket" : "binance",
      product: prediction ? "PREDICTION_CLAIM" : "SPOT",
      instrument, market, outcome,
    });
    receipts.push(record);
    const phase = index % 5;
    statuses[id] = baseStatus(id, "ETH", strategy, {
      venue: record.venue, product: record.product, instrument, outcome,
      ...(phase === 1 ? { stopped: true, stop_durable: true, lease_active: false, send_control: "PARENT_STOP" } : {}),
      ...(phase === 2 ? { restored: false } : {}),
      ...(phase === 3 ? { stopped: true, stop_durable: null } : {}),
    });
    const rawProfit = index % 11 === 0 ? null : ((index % 9) - 4) * 2.25 + (index % 3 === 0 ? 1.5 : 0);
    const profit = rawProfit === null ? null : rawProfit.toFixed(2);
    books.push(book(strategy, {
      contract: "desk-" + id, profit, unrealized_profit: null, quote_realized_net: profit ?? "7",
      initial_principal: "500", free: "500", principal: "500", committed: "500",
      surplus: profit, loss: profit && profit.startsWith("-") ? "0" : null, deployed: "500", net_inflow: "500",
    }));
  }
  return {
    receipts: receipts.sort((a, b) => b.submitted - a.submitted),
    statuses,
    view: {
      environment: "live", account_id: "ETH", revision: "21", observed_at_ms: (now - 5) * 1000,
      stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC",
      manual_free: "480.00", managed_principal: "50000", allocatable: "480.00", loss: null, in_transit: null,
      strategies: books.map(entry => entry.strategy_id), tasks: ["desk"], books,
    },
  };
}

const EXTRA_CSS = `
body { margin:0; }
.fixture-ribbon { display:flex; align-items:center; gap:12px; flex-wrap:wrap; padding:7px 20px; border-bottom:1px solid var(--border); background:var(--raised); color:var(--secondary); font:12px/1.5 "Segoe UI","Microsoft YaHei UI",sans-serif; }
.fixture-ribbon strong { color:var(--accent-strong); font-size:11px; letter-spacing:.08em; text-transform:uppercase; }
#root { box-sizing:border-box; max-width:1480px; min-height:0; margin:0 auto; padding:20px 28px 36px; }
@media (max-width:600px) { .fixture-ribbon { padding:6px 12px; } #root { padding:14px 12px 28px; } }
`;

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const built = bundle();
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  const open = async (width, height, theme) => {
    const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: 1 });
    const errors = [];
    page.on("pageerror", error => errors.push(String(error)));
    await page.route("**/*", route => route.request().isNavigationRequest()
      ? route.fulfill({
        contentType: "text/html",
        body: "<!doctype html><html lang=\"zh-CN\" data-theme=\"" + theme + "\"><head><meta charset=\"utf-8\"><style>" +
          built.css + EXTRA_CSS + "</style></head><body><div class=\"fixture-ribbon\"><strong>UI preview</strong><span>" +
          "Synthetic fixture data · no account, live service, or trading connection</span></div><div id=\"root\"></div></body></html>",
      })
      : route.abort());
    await page.goto("https://fixture.invalid/");
    await page.addScriptTag({ content: built.js });
    await page.evaluate(() => document.fonts.ready);
    return { page, errors };
  };

  const fixture = monitorFixture();
  for (const shot of [
    { file: "my-contracts-light-zh.png", language: "zh", theme: "light", width: 1440, height: 1100, wait: "共享分账 · 关联 2 份合同" },
    { file: "my-contracts-dark-en.png", language: "en", theme: "dark", width: 1440, height: 1100, wait: "Shared book · 2 contracts" },
    { file: "my-contracts-narrow-light-zh.png", language: "zh", theme: "light", width: 430, height: 1000, wait: "共享分账 · 关联 2 份合同" },
  ]) {
    const { page, errors } = await open(shot.width, shot.height, shot.theme);
    await page.evaluate(({ fixture, language, theme }) => {
      window.testState.selectedAccount = "ETH";
      window.testState.accounts[0].alias = language === "zh" ? "主账户" : "Main account";
      window.testState.receipts = fixture.receipts;
      window.testState.statuses = fixture.statuses;
      window.testState.views.ETH = fixture.view;
      window.renderManual("manage", language, theme);
    }, { fixture, language: shot.language, theme: shot.theme });
    await page.getByText(shot.wait, { exact: true }).waitFor({ state: "visible" });
    await page.waitForFunction(() => document.querySelectorAll(".monitor-state.running").length === 1
      && document.querySelectorAll(".monitor-state.pending").length === 1
      && document.querySelectorAll(".monitor-state.stopped").length === 1
      && document.querySelectorAll(".monitor-state.unknown").length === 1);
    await page.waitForTimeout(120);
    await page.screenshot({ path: path.join(OUT, shot.file), fullPage: true });
    assert.deepEqual(errors, []);
    console.log("rendered", shot.file, await page.evaluate(() => ({ width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight })));
    await page.close();
  }

  {
    const { page, errors } = await open(1440, 1050, "light");
    const proposalId = "9f3a72d1c5e84a16b0d4f6e28c7a91d34e5f60718293a4b5c6d7e8f9012345ab";
    const contract = {
      schema: "myrmeon-manual-contract/1", account: "ETH",
      strategy: { manifest: { strategy_id: "five_shares" }, program: { rules: [{ action: { kind: "CUSTOM_STRATEGY", language: "PYTHON", name: "five_shares", source_sha256: "b".repeat(64) } }] } },
      execution: { venue: "binance", product: "SPOT", instrument: "ETHUSDT", base: "ETH", quote: "USDT" },
      limits: { max_order: "100" }, validity: { expires_at: "2027-01-31T08:00:00+08:00" },
    };
    await page.evaluate(({ proposalId, contract }) => {
      window.testState.selectedAccount = "ETH";
      window.testState.accounts[0].alias = "主账户";
      window.testState.proposalRows = [{ id: proposalId, received: Math.floor(Date.now() / 1000) - 480 }];
      window.testState.proposals = { [proposalId]: { principal: "deepseek-agent", contract } };
      window.testState.importFilename = "five_shares.py";
      window.renderManual("inbox", "zh", "light");
    }, { proposalId, contract });
    await page.getByRole("button", { name: "打开草稿", exact: true }).click();
    await page.getByText("Agent 提案 · 仅草稿", { exact: true }).waitFor({ state: "visible" });
    await page.getByRole("button", { name: "选择 Python 文件", exact: true }).click();
    await page.getByText("five_shares.py", { exact: true }).waitFor({ state: "visible" });
    await page.waitForTimeout(120);
    await page.screenshot({ path: path.join(OUT, "agent-proposal-verified-light-zh.png"), fullPage: true });
    assert.deepEqual(errors, []);
    console.log("rendered agent-proposal-verified-light-zh.png", await page.evaluate(() => ({ width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight })));
    await page.close();
  }

  {
    const { page, errors } = await open(1440, 1150, "light");
    const fixture = manyFixture(100);
    await page.evaluate(fixture => {
      window.testState.selectedAccount = "ETH";
      window.testState.accounts[0].alias = "主账户";
      window.testState.receipts = fixture.receipts;
      window.testState.statuses = fixture.statuses;
      window.testState.views.ETH = fixture.view;
      window.renderManual("manage", "zh", "light");
    }, fixture);
    await page.getByText("显示第 1–4 项，共 100 项", { exact: true }).waitFor({ state: "visible" });
    await page.getByText("第 1 / 25 页", { exact: true }).waitFor({ state: "visible" });
    await page.waitForFunction(() => document.querySelectorAll(".monitor-state.running").length === 1
      && document.querySelectorAll(".monitor-state.pending").length === 1
      && document.querySelectorAll(".monitor-state.stopped").length === 1
      && document.querySelectorAll(".monitor-state.unknown").length === 1);
    await page.waitForTimeout(120);
    await page.screenshot({ path: path.join(OUT, "my-contracts-many-light-zh.png"), fullPage: true });
    assert.deepEqual(errors, []);
    console.log("rendered my-contracts-many-light-zh.png", await page.evaluate(() => ({ width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight })));
    await page.close();
  }

  {
    const { page, errors } = await open(1440, 1150, "light");
    const fixture = monitorFixture();
    await page.evaluate(fixture => {
      window.testState.selectedAccount = "ETH";
      window.testState.accounts[0].alias = "主账户";
      window.testState.receipts = fixture.receipts;
      window.testState.statuses = fixture.statuses;
      window.testState.views.ETH = fixture.view;
      window.renderManual("manage", "zh", "light");
    }, fixture);
    await page.getByText("共享分账 · 关联 2 份合同", { exact: true }).waitFor({ state: "visible" });
    await page.locator(".monitor-card").filter({ has: page.locator("h3", { hasText: "momentum_eth" }) })
      .getByRole("button", { name: "管理", exact: true }).click();
    const controls = page.getByRole("region", { name: "合同操作面板", exact: true });
    await controls.getByRole("button", { name: "紧急停止整个账户发送", exact: true }).waitFor({ state: "visible" });
    await page.mouse.move(8, 80);
    await page.waitForTimeout(120);
    await page.screenshot({ path: path.join(OUT, "my-contracts-controls-light-zh.png"), fullPage: true });
    assert.deepEqual(errors, []);
    console.log("rendered my-contracts-controls-light-zh.png", await page.evaluate(() => ({ width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight })));
    await page.close();
  }

  await browser.close();
  console.log("WROTE", OUT);
})().catch(error => { console.error(error); process.exit(1); });
