// In-memory React fixture. No Tauri process, account, profile, PG or venue.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { build } from "vite";

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE || "playwright-core");
const root = fileURLToPath(new URL("..", import.meta.url));
const entry = resolve(root, "tests/account-stop.jsx").replaceAll("\\", "/");
const result = await build({
  root, configFile: false, logLevel: "error", esbuild: { jsx: "automatic" },
  define: { "process.env.NODE_ENV": JSON.stringify("production") },
  plugins: [{
    name: "account-stop-fixture",
    resolveId(id) { if (id === entry) return id; },
    load(id) {
      if (id !== entry) return;
      return `import { createRoot } from "react-dom/client";
        import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
        import { SettingsPage } from "../src/pages/Settings";
        import { ManualLive } from "../src/pages/lane/ManualLive";
        import styles from "../src/styles.css?inline";
        import settingsStyles from "../src/pages/settings.css?inline";
        const sheet = document.createElement("style");
        sheet.textContent = styles + settingsStyles;
        document.head.appendChild(sheet);
        const root = createRoot(document.body);
        const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
        window.show = (settings, language = "en") => root.render(<QueryClientProvider client={client}>
          {settings ? <SettingsPage language={language} onTheme={()=>{}} /> : <ManualLive language={language} />}
        </QueryClientProvider>);
        window.show(true);`;
    }
  }],
  build: { write: false, minify: false, rollupOptions: { input: entry } }
});
const code = result.output.find(chunk => chunk.isEntry).code;
const cases = process.env.STOP_REVIEW_CASES
  ? JSON.parse(readFileSync(process.env.STOP_REVIEW_CASES, "utf8")) : null;
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.CHROMIUM_PATH || undefined,
  args: ["--disable-background-networking", "--disable-component-update", "--disable-sync",
         "--host-resolver-rules=MAP * ~NOTFOUND"],
});
console.log("Chromium", browser.version());
try {
  const page = await browser.newPage();
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on("pageerror", error => { errors.push(String(error)); console.error(String(error)); });
  await page.route("**/*", route => route.fulfill({ contentType: "text/html", body: "<html><body></body></html>" }));
  await page.goto("http://127.0.0.1/");
  await page.evaluate(cases => {
    const owner = {account_id:"demo", alias:"demo", environment:"LIVE", venue:"binance", product:"SPOT",
      credential_revision:3, revision:3, credential_state:"CONFIGURED", state:"CONFIGURED", live_enabled:true};
    window.state = "maintenance";
    window.actions = [];
    window.calls = [];
    const proof = (id, durable) => ({command_id:id, service_closed:true, gateway_closed:true, emergency:true,
      local_revoked:durable, journal_persisted:false, sequence:"42", observed_at_ms:Date.now()});
    window.__TAURI_INTERNALS__ = { async invoke(method, args = {}) {
      window.calls.push(method);
      switch (method) {
        case "settings_snapshot": return {proxy:{value:"direct"}};
        case "settings_preferences": return {preferences:{}};
        case "accounts_status": return {accounts:[owner]};
        case "accounts_observations": return {accounts:window.state === "blocked" ? {demo:{
          credential_revision:3,identity_comparison:"MATCH",balances:{current:true,assets:[]}}} : {}};
        case "accounts_refresh":
          if (window.state === "blocked") return {ok:true, account:"demo",local:{
            state:"queued", writer:"w", epoch:5, revision:3, ticket:9,
            review_before:{held_count:1, legacy_missing_position:3, last_result:"AWAITING_EVIDENCE"}}};
          return {ok:false, account:"demo", error:"CLOB_AUTH_REJECTED"};
        case "manual_live_contract": throw Error("No contract service");
        case "personal_accounts": {
          if (window.state === "error") throw Error("Disconnected");
          const id = window.actions.at(-1)?.commandId ?? "maintenance";
          const row = {...owner, stop_registration:"first", stop_target:"registered", allowed_actions:[]};
          const data = {
            unknown: {service_status:"control_unavailable", detail:"CONTROL_EXIT_UNVERIFIED", allowed_actions:["retry"]},
            blocked: {service_status:"needs_review", local_read:{finished:9,matched:9,trusted:true,
              cash:{asset:"USDT",desk_free:"5",shared_free:"12",ledger_free:"17",available:"16",venue_free:"16",reserved:"3"}},
              service_control:{active_stop:"MAINTENANCE", writer_instance_id:"w", restore_epoch:5,
                order_isolation:{held_count:1, attempts:4, last_result:"AWAITING_EVIDENCE",
                  last_failure:"HISTORY_FEE_DENOMINATION", stage:"LOCAL_HISTORY", field:"fee_asset",
                  scope:"HISTORY", local_ref:"order-3/fill-1", legacy_missing_position:2, retryable:false}}},
            incident: {service_status:"needs_review", missing_evidence:["EXTERNAL_ACCOUNT_WITNESS_REQUIRED"],
              service_control:{order_review:{unknown_count:1,conflict_count:1,reasons:["ORDER_LOOKUP_NO_ID","private-id"]},
                order_isolation:{held_count:0,retrying:true,attempts:3,retry_after_ms:2000,last_result:"RETRY_PENDING", last_failure:"WALLET_LOGS_UNVERIFIED"},
                recovery_proof:{account_history:false}}},
            rechecked: {service_status:"stopped", detail:"AWAITING_SEND_GRANT", allowed_actions:["resume"],
              service_control:{recovery_basis:"ORDER_RESERVES_RETAINED", personal_review_ready:false,
                economic_restore_complete:false, order_isolation:{held_count:1},stopped:true,gateway_stopped:true}},
            held: {service_status:"available",service_control:{recovery_basis:"ORDER_RESERVES_RETAINED",
              personal_review_ready:true, economic_restore_complete:false, order_isolation:{held_count:1,
                last_result:"RESERVES_RETAINED", history_status:"RETRY_PENDING", history_retry_after_ms:32000,
                history_attempts:3, last_failure:"WALLET_LOGS_UNVERIFIED", retryable:true},
              account_sync_ready:true,send_control:"AUTHORIZED",stopped:false,gateway_stopped:false}},
            exited: {service_status:"offline", detail:"CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED", allowed_actions:["resume"]},
            maintenance: {service_status:"maintenance_stopped", allowed_actions:["resume"],
              stop_observation:{...proof(id,true), emergency:false}},
            offline: {service_status:"control_unavailable", database_issue:"RECOVERY_DB_UNREACHABLE"},
            recovery: {service_status:"needs_review", missing_evidence:["VENUE_TAPE"], stop_observation:proof("independent-stop",false)},
            available: {service_status:"available", stop_observation:{...proof(null,false),
              emergency:false, service_closed:false, gateway_closed:false, sequence:null}},
            replacement: {service_status:"sync_unverified", stop_registration:"second", stop_target:"replacement"},
            ...cases,
          }[window.state];
          return {accounts:[{...row,...data},{...owner, account_id:"other", alias:"other",
            service_status:"not_enabled", allowed_actions:[]}]};
        }
        case "personal_account_stop": {
          window.actions.push(args);
          if (window.actions.length === 3) {
            await new Promise(resolve => { window.finish = resolve; });
            throw Error("Lost reply");
          }
          window.state = "offline";
          const id = window.actions.length === 1 ? args.commandId : "old-command";
          return {account_id:"demo", registration:"first", command_id:id, evidence:proof(id,id==="old-command")};
        }
        default: throw Error("Unexpected call " + method);
      }
    }};
  }, cases);
  await page.addScriptTag({content:code, type:"module"});
  const button = name => page.getByRole("button",{name,exact:true});
  const stop = button("Emergency STOP · demo");
  const panel = page.getByRole("region",{name:"Account emergency stop"});
  const review = async settings => {
    if (!cases) return;
    const view = settings ? "Settings" : "Manual Live";
    const warning = page.locator(".order-recovery");
    const click = async state => {
      await page.evaluate(state => { window.state = state; }, state);
      await button("Check stop status").click();
    };
    for (const stale of ["otherWriter", "otherEpoch"]) {
      await click("matching");
      await warning.filter({ hasText: /Open spot order records disagree\. Missing: venue trade\/terminal export/ }).waitFor();
      const text = await warning.innerText();
      assert.equal(text.split("Open spot order records disagree").length, 2);
      assert.doesNotMatch(text, /private-row|LIABILITY_COLLECTION/);
      assert.equal(await button("Connect / restore account").count(), 0);
      if (stale === "otherWriter") {
        if (process.env.STOP_FIXTURE_IMAGES) await warning.screenshot({
          path:resolve(process.env.STOP_FIXTURE_IMAGES, view.replaceAll(" ", "-") + "-recovery.png")
        });
        await page.evaluate(settings => window.show(settings, "zh"), settings);
        await page.getByText(/现货挂单记录不一致。缺少：场所成交 \/ 终态导出/).waitFor();
        await page.evaluate(settings => window.show(settings), settings);
        await warning.waitFor();
      }
      await click(stale);
      await warning.filter({ hasText: "Open spot order records disagree" }).waitFor({state:"hidden"});
      await warning.waitFor();
      assert.doesNotMatch(await warning.innerText(), /Missing|private-row|records disagree/);
    }
    await click("conflictOnly");
    await warning.filter({ hasText:"Spot order identities conflict." }).waitFor();
    assert.doesNotMatch(await warning.innerText(), /Missing/);
    await click("offline");
    await page.getByText(/PostgreSQL is not responding/).first().waitFor();
    await warning.waitFor({state:"hidden"});
    assert.equal(await page.evaluate(() => window.actions.length), settings ? 1 : 2);
    console.log("PASS", view, "English and Chinese conflict with missing export, writer and epoch replacement, standalone conflict, no resend");
  };
  const check = async (state, expected) => {
    await page.evaluate(state => { window.state = state; }, state);
    await button("Check stop status").click();
    await panel.getByText(expected).first().waitFor();
  };
  await button("Accounts").click();
  await button("demo").click();
  await panel.getByText(/Existing orders may still fill/).waitFor();
  await page.evaluate(() => { window.state = "unknown"; });
  await button("Refresh account connection").click();
  await page.getByText(/Polymarket rejected authentication/).waitFor();
  await page.getByText(/previous process may still be running/).waitFor();
  assert.equal(await button("Resume local service").count(), 0);
  await page.evaluate(() => window.show(true, "zh"));
  await button("账号连接状态刷新").waitFor();
  const query = button("重新查询本机交易服务状态");
  await query.click();
  await page.locator(".service-actions").getByText(/已查询/).waitFor();
  const status = page.locator(".order-recovery");
  await page.evaluate(() => { window.state = "incident"; });
  await query.click();
  await status.getByText(/1 笔历史订单/).waitFor();
  const diagnosis = await status.innerText();
  for (const part of [/缺少有效的订单编号/, /1 笔订单记录存在冲突/, /账户历史余额/, /约 2 秒后/, /链上成交记录未核实/, /勿重复提交/]) {
    assert.match(diagnosis, part);
  }
  assert.doesNotMatch(diagnosis, /private-id|已为 0 笔/);
  assert.equal(await button("恢复本机服务").count(), 0);
  if (!cases) {
    await page.evaluate(() => { window.state = "blocked"; });
    await button("账号连接状态刷新").click();
    await status.getByText(/与刷新前相比/).waitFor();
    const blocked = await status.innerText();
    for (const text of [/维护停止仍生效/, /等待新证据/, /本机成交历史/, /范围：历史记录/, /费用币种/, /order-3\/fill-1/, /3 → 2/]) {
      assert.match(blocked, text);
    }
    assert.doesNotMatch(blocked, /后台正在|秒后重新/);
    assert.equal(await button("恢复本机服务").count(), 0);
    await page.getByText(/已完成本次余额核验/).waitFor();
    await page.getByText("账户可用余额 16 USDT").waitFor();
    const cash = page.locator("details").filter({hasText:"余额明细"});
    assert.equal(await cash.evaluate(el => el.open), false);
    await cash.locator("summary").click();
    assert.match(await cash.innerText(), /手动账户闲钱 5 ＋ 策略可共享闲钱 12 ＝ 账本可用 17 USDT/);
    console.log("PASS available balance, collapsed details and exact cash breakdown");
    console.log("PASS maintenance STOP, historical field and refresh comparison, no resume");
  }
  await page.evaluate(() => { window.state = "rechecked"; });
  await query.click();
  await status.getByText(/确认恢复后才能审核新单/).waitFor();
  await button("恢复本机服务").waitFor();
  assert.doesNotMatch(await status.innerText(), /新订单会单独核验/);
  await page.evaluate(() => { window.state = "held"; });
  await query.click();
  await status.getByText(/新订单会单独核验/).waitFor();
  assert.match(await status.innerText(), /已为 1 笔订单保留/);
  assert.doesNotMatch(await status.innerText(), /缺少有效的订单编号|目前不能下新单/);
  if (!cases) {
    assert.match(await status.innerText(), /后台历史补查.*约 32 秒后自动重试/);
    assert.match(await status.innerText(), /上次历史补查未通过/);
  }
  console.log("PASS pending order, historical evidence, reserved independent requests and read-only status check");
  await page.evaluate(() => { window.state = "exited"; });
  await query.click();
  await page.getByText(/上次启动失败/).waitFor();
  const recover = button("恢复本机服务");
  await recover.waitFor();
  assert.ok((await recover.boundingBox()).y > (await page.locator(".settings-service strong").first().boundingBox()).y);
  assert.equal(await page.evaluate(() => window.calls.filter(m => m === "accounts_refresh").length), cases ? 1 : 2);
  assert.equal(await page.evaluate(() => window.calls.some(m => /operator_contract|personal_account_stop/.test(m))), false);
  if (process.env.STOP_FIXTURE_IMAGES) await page.locator(".settings-service").screenshot({path:resolve(process.env.STOP_FIXTURE_IMAGES,"service-repair.png")});
  await page.evaluate(() => { window.state = "maintenance"; });
  await query.click();
  await query.waitFor({state:"hidden"});
  await page.evaluate(() => window.show(true));
  console.log("PASS account refresh, local read-only recheck, failed startup notice and separate recovery");
  await panel.getByText(/Existing orders may still fill/).waitFor();
  await stop.click();
  await panel.getByText(/Original receipt/).waitFor();
  await panel.getByText(/Current stop status unconfirmed/).waitFor();
  assert.match(await panel.innerText(), /New order entry closed · Send gateway closed · Local revocation unsaved · Journal unsaved/);
  await page.getByText(/PostgreSQL is not responding/).first().waitFor();
  if (process.env.STOP_FIXTURE_IMAGES) await panel.screenshot({path:resolve(process.env.STOP_FIXTURE_IMAGES,"settings.png")});
  console.log("PASS Settings owner action during maintenance, memory-only ACK and disconnected status");
  await review(true);
  await page.evaluate(() => window.show(false));
  await button("My contracts").click();
  await page.waitForFunction(() => window.calls.includes("manual_live_contract"));
  await panel.getByText(/Original receipt/).waitFor();
  await stop.click();
  await panel.getByText(/Receipt unconfirmed/).waitFor();
  assert.doesNotMatch(await panel.innerText(), /Local revocation saved/);
  await review(false);
  await check("recovery", /Emergency stop active/);
  assert.equal(await page.locator(".personal-account-bar .order-recovery").count(), 0);
  await panel.getByText("independent-stop").waitFor();
  await panel.getByText(/Receipt unconfirmed/).waitFor();
  if (process.env.STOP_FIXTURE_IMAGES) await panel.screenshot({path:resolve(process.env.STOP_FIXTURE_IMAGES,"manual.png")});
  await check("available", /conflicts with an earlier emergency stop/);
  await check("error", /Current stop status unconfirmed/);
  await panel.getByText(/Last confirmed emergency stop/).waitFor();
  console.log("PASS Manual Live without contract service, stale ACK, blocked recovery and conflicting status");
  await stop.click();
  await page.waitForFunction(() => !!window.finish);
  await panel.getByText(/Requesting emergency stop/).waitFor();
  assert.equal(await stop.isDisabled(),true);
  await page.evaluate(() => { window.state="replacement"; window.finish(); });
  await panel.getByText(/STOP request/).waitFor({state:"hidden"});
  assert.doesNotMatch(await panel.innerText(), /Original receipt|Last confirmed emergency stop/);
  if (cases) {
    const calls = await page.evaluate(() => [...new Set(window.calls)]);
    console.log("Observed mock IPC operations", calls);
    assert.deepEqual(calls.filter(method => /resume|submit|authorize|execute|cancel|place_order/.test(method)), []);
  }
  const actions = await page.evaluate(() => window.actions);
  assert.equal(actions.length,3);
  for (const action of actions) {
    assert.deepEqual(Object.keys(action).sort(),["account","commandId","target"]);
    assert.equal(action.account,"demo");
    assert.equal(action.target,"registered");
    assert.match(action.commandId,/^[0-9a-f]{32}$/);
  }
  assert.equal(new Set(actions.map(a=>a.commandId)).size,3);
  assert.deepEqual(errors,[]);
  console.log("PASS no automatic retry after lost reply and no old receipt on replacement");
} finally {
  await browser.close();
}
