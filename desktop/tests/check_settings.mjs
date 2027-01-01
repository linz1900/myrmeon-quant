// In-memory Settings UI. All Tauri responses and network traffic are isolated.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";
import { build } from "vite";

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE || "playwright-core");
const root = fileURLToPath(new URL("..", import.meta.url));
const entry = fileURLToPath(new URL("fixture-settings.jsx", import.meta.url)).replaceAll("\\", "/");
const result = await build({
  root, configFile: false, logLevel: "error", esbuild: { jsx: "automatic" },
  plugins: [{
    name: "settings-fixture",
    resolveId(id) { if (id === entry) return id; },
    load(id) {
      if (id !== entry) return;
      return `import { createRoot } from "react-dom/client";
        import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
        import { SettingsPage } from "../src/pages/Settings";
        import base from "../src/styles.css?inline";
        import settings from "../src/pages/settings.css?inline";
        const style = document.createElement("style");
        style.textContent = settings + base;
        document.head.appendChild(style);
        const root = createRoot(document.body);
        const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
        window.refreshBuild = () => client.invalidateQueries({ queryKey:["settings","build"] });
        window.show = (language, theme) => {
          document.documentElement.dataset.theme = theme;
          root.render(<QueryClientProvider client={client}>
            <div className="shell"><main><SettingsPage language={language} theme={theme} onTheme={()=>{}} /></main></div>
          </QueryClientProvider>);
        };
        window.show("en", "dark");`;
    },
  }],
  build: { write: false, minify: false, rollupOptions: { input: entry } },
});
const browser = await chromium.launch({ headless:true, executablePath:process.env.CHROMIUM_PATH || undefined,
  args:["--disable-background-networking", "--disable-component-update", "--disable-sync", "--host-resolver-rules=MAP * ~NOTFOUND"] });
try {
  const page = await browser.newPage({ timezoneId:"UTC" });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on("pageerror", e => errors.push(String(e)));
  await page.route("**/*", r => r.fulfill({ contentType:"text/html", body:"<body></body>" }));
  await page.goto("http://127.0.0.1/");
  await page.evaluate(() => {
    window.probes = 0;
    window.permissions = {research:false, paper:false, live_proposal:false, revision:"legacy"};
    window.writes = [];
    window.connection = {status:"RECONNECT_AFTER_UPGRADE", installed_version:"2.5.0", connected_version:"2.5.0",
      same_slot:false, effective_scopes:null, observed_at_ms:Date.now(), expires_at_ms:null};
    window.unexpectedCalls = [];
    const spot = { account_id:"spot-a", environment:"LIVE", venue:"binance", product:"SPOT",
      revision:1, credential_revision:1, state:"CONFIGURED", allowed_actions:[] };
    const other = { ...spot, account_id:"prediction-b", venue:"polymarket", product:"PREDICTION_CLAIM" };
    window.info = { running:"2.5.0-rc.8", selected:"2.5.0", selection:"mismatch", manifest_sha256:"a".repeat(64) };
    window.__TAURI_INTERNALS__ = { async invoke(method, args) {
      if (method === "ai_connection_get") {
        if (!window.connection) throw Error("Offline");
        return window.connection;
      }
      if (method === "ai_permissions_get") return window.permissions;
      if (method === "ai_permissions_set") {
        window.writes.push(args);
        window.permissions = {...args.values, revision:"edit-" + window.writes.length};
        if (window.lostReply) throw Error("Lost acknowledgement");
        return window.permissions;
      }
      if (method === "settings_snapshot") return { proxy:{value:"direct"}, version:{mcp:"obsolete"} };
      if (method === "settings_preferences") return { preferences:{} };
      if (method === "settings_build" && window.info) return window.info;
      if (method === "accounts_status") return {accounts:[spot, other]};
      if (method === "accounts_observations") return {accounts:{
        "spot-a":{credential_revision:1, identity_comparison:"MATCH",
          balances:{current:true, assets:[{asset:"USDT", free:"12345.1234567800", locked:"0.0000"}]},
          summary:{asset:"USDT", cash:"12345.1234567800"}},
      }};
      if (method === "personal_accounts") return {accounts:[
        {...spot, service_status:"available", trading_authorized:false, stop_target:"test", stop_registration:"r",
          stop_observation:{emergency:false, service_closed:false, gateway_closed:false, observed_at_ms:Date.UTC(2026,11,31)}},
        {...other, service_status:"not_enabled", trading_authorized:true},
      ]};
      if (method === "settings_probe") {
        window.probes++;
        const read = { route:"direct", product:"SPOT", source:"api.binance.com", symbol:"BTCUSDT", checked_at_ms:Date.UTC(2026,11,31,9,12,34) };
        if (window.probes === 1) return { ...read, reachable:true, bid:"10.22", ask:"10.33" };
        if (window.probes === 2) return new Promise((_, reject) => { window.fail = () => reject(Error("offline")); });
        return { ...read, reachable:false, error:"HTTP_502" };
      }
      if (method !== "settings_build") window.unexpectedCalls.push(method);
      throw Error("Unavailable");
    }};
  });
  await page.addScriptTag({content:result.output.find(chunk => chunk.isEntry).code, type:"module"});
  const click = name => page.getByRole("button", { name, exact:true }).click();
  await click("Network");
  await page.getByText(/only the public Binance Spot BTCUSDT/).waitFor();
  assert.equal(await page.evaluate(() => window.probes), 0);
  await click("Test Binance Spot");
  const status = page.locator(".settings-network [role=status]");
  await page.getByText(/Bid and ask received/).waitFor();
  assert.match(await status.innerText(), /9:12:34.*api.binance.com.*BTCUSDT.*10.22 \/ 10.33/);
  await click("Test Binance Spot");
  await page.getByText(/Testing…/).waitFor();
  assert.doesNotMatch(await status.innerText(), /10.22/);
  await page.evaluate(() => window.fail());
  await page.getByText(/did not complete/).waitFor();
  assert.doesNotMatch(await status.innerText(), /10.22|received/);
  await click("Test Binance Spot");
  await page.getByText(/HTTP_502/).waitFor();
  assert.doesNotMatch(await status.innerText(), /10.22|received/);
  await click("About");
  const facts = page.locator(".about-facts");
  await facts.getByText("2.5.0-rc.8").waitFor();
  assert.match(await facts.innerText(), /2.5.0 · Version mismatch/);
  assert.match(await facts.innerText(), /aaaaaaaaaaaa/);
  await page.evaluate(() => { window.info = { running:"2.5.0", selection:"pending" }; return window.refreshBuild(); });
  await facts.getByText(/Switch pending/).waitFor();
  assert.doesNotMatch(await facts.innerText(), /obsolete|aaaaaaaaaaaa|Version mismatch/);
  await page.evaluate(() => { window.info = null; return window.refreshBuild(); });
  await facts.getByText("Unknown", {exact:true}).first().waitFor();
  await facts.getByText("2.5.0", {exact:true}).waitFor({state:"hidden"});
  assert.doesNotMatch(await facts.innerText(), /Switch pending|2.5.0/);
  assert.equal(await page.evaluate(() => window.probes), 3);
  await click("AI access");
  const diagnostics = page.locator(".ai-connection");
  const read = page.getByRole("checkbox", {name:"Read live trading data"});
  await diagnostics.getByText(/Installation changed/).waitFor();
  assert.equal(await read.isChecked(), false);
  assert.deepEqual(await diagnostics.locator("dd").allTextContents(), ["2.5.0", "2.5.0", "Different", "Unconfirmed"]);
  assert.match(await diagnostics.innerText(), /Reconnect Myrmeon MCP.*No writes are replayed/);
  if (process.env.SETTINGS_FIXTURE_IMAGES) await page.screenshot({
    path:resolve(process.env.SETTINGS_FIXTURE_IMAGES, "agent-reconnect-en.png"), fullPage:true
  });
  await read.check();
  await page.getByText("Local permissions saved").waitFor();
  assert.deepEqual(await page.evaluate(() => window.writes), [{values:{
    research:false, paper:false, live_proposal:false, live_read:true}, expectedRevision:"legacy"}]);
  await page.evaluate(() => { window.connection = {...window.connection, status:"RECENT", same_slot:true,
    expires_at_ms:Date.now()+1500, effective_scopes:["live_read"]}; });
  await click("Check connection again");
  await diagnostics.getByText("Live read access", {exact:true}).waitFor();
  await page.evaluate(() => window.show("zh", "light"));
  await diagnostics.getByText("实盘只读", {exact:true}).waitFor();
  if (process.env.SETTINGS_FIXTURE_IMAGES) await page.screenshot({
    path:resolve(process.env.SETTINGS_FIXTURE_IMAGES, "agent-recent-zh.png"), fullPage:true
  });
  await diagnostics.getByText(/连接记录已过期/).waitFor();
  assert.equal(await diagnostics.locator("dd").last().innerText(), "未确认");
  await page.evaluate(() => { window.show("en","dark"); window.connection = null; });
  await click("Check connection again");
  await diagnostics.getByText(/Connection unverified/).waitFor();
  assert.equal(await read.isChecked(), true);
  assert.equal(await page.evaluate(() => window.writes.length), 1);
  await page.evaluate(() => { window.lostReply = true; });
  await click("Turn all off");
  await page.getByText(/Save unconfirmed/).waitFor();
  await click("Check connection again");
  assert.equal(await read.isChecked(), false);
  assert.equal(await page.evaluate(() => window.writes.length), 2);
  assert.equal(await page.evaluate(() => window.writes[1].expectedRevision), "edit-1");
  console.log("PASS independent live_read, old defaults, same-version slot, effective scopes, expiry, offline and lost write without replay");
  await click("Accounts");
  await click("prediction-b");
  await page.getByRole("button", {name:"Revoke authorization"}).waitFor();
  const list = page.locator(".account-list");
  assert.deepEqual(await list.locator("tr.selected td").allTextContents().then(cells => cells.slice(-2)),
    ["Trading service not set up", "Authorized"]);
  assert.equal(await page.locator(".account-stop").count(), 0);
  await click("spot-a");
  await page.getByRole("button", {name:"Authorize trading"}).waitFor();
  assert.deepEqual(await list.locator("tr.selected td").allTextContents().then(cells => cells.slice(1)),
    ["Up to date", "Available", "Not authorized"]);
  for (const [language, theme, width] of [["en","dark",1280],["zh","light",760],["en","light",450]]) {
    await page.setViewportSize({width, height:850});
    await page.evaluate(([language, theme]) => window.show(language, theme), [language, theme]);
    const stop = page.getByRole("button", {name:language === "zh" ? "紧急停止整个账户 · spot-a" : "Emergency STOP · spot-a"});
    await stop.waitFor();
    assert.equal(await page.locator(".account-stop details").evaluate(el => el.open), false);
    assert.match(await page.locator(".exchange-balances").innerText(), /12345\.1234567800 USDT/);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    assert.equal(await list.evaluate(el => el.scrollWidth > el.clientWidth), false);
    assert.equal(await stop.evaluate(el => el.scrollWidth > el.clientWidth), false);
    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
    assert.ok(await stop.evaluate(el => el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= window.innerHeight));
    await page.evaluate(() => window.scrollTo(0,0));
    if (process.env.SETTINGS_FIXTURE_IMAGES) await page.screenshot({
      path:resolve(process.env.SETTINGS_FIXTURE_IMAGES, `settings-${language}-${theme}-${width}.png`), fullPage:true
    });
  }
  assert.deepEqual(await page.evaluate(() => window.unexpectedCalls), []);
  console.log("PASS account reading, service and grant split, owner STOP, precise balances and responsive bilingual rows");
  assert.deepEqual(errors, []);
  console.log("PASS Settings explicit scope, timestamp, retries, pending switch and unknown build");
} finally {
  await browser.close();
}
