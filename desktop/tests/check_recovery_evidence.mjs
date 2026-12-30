// Compile the display function in memory. No account or desktop process.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
const require = createRequire(import.meta.url);
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const built = esbuild.buildSync({
  jsx: "automatic", stdin: { contents: 'export { accountStatusTone, accountStatusLabel, independentReviewAvailable, missingEvidenceLabel } from "./personalAccounts"; export { AccountRecovery } from "./pages/AccountRecovery";',
    resolveDir: fileURLToPath(new URL("../src/", import.meta.url)) },
  write: false, bundle: true, platform: "node", format: "cjs",
});
const target = {};
new Function("module", "require", built.outputFiles[0].text)(target, require);
const label = target.exports.missingEvidenceLabel;
const conflict = "EXTERNAL_WALLET_FILL_UNRESOLVED";
assert.equal(label([], "en"), "");
assert.equal(label(undefined, "en", [conflict, conflict, "private-id"]), "Unattributed wallet fill.");
assert.equal(label(["VENUE_TAPE"], "en", ["SPOT_OPEN_SET_MISMATCH"]),
  "Open spot order records disagree. Missing: venue trade/terminal export");
assert.equal(label(["ACCOUNT_WITNESS"], "zh", ["WALLET_FILL_INDEX_DISAGREEMENT"]),
  "钱包成交记录不一致。缺少：账户余额 / 持仓快照");
assert.equal(label(["VENUE_TAPE"], "en"), "Missing: venue trade/terminal export");
const { independentReviewAvailable, accountStatusLabel } = target.exports;
const account = { service_status:"available", trading_authorized:true,
  service_control:{stopped:false, gateway_stopped:false, send_control:"AUTHORIZED",
    personal_review_ready:true, economic_restore_complete:false, account_sync_ready:true,
    recovery_basis:"ORDER_RESERVES_RETAINED", order_isolation:{held_count:0} } };
assert.equal(accountStatusLabel(account,"zh"), "运行正常 · 可提交新订单");
assert.equal(independentReviewAvailable(account), true);
assert.equal(independentReviewAvailable({...account, service_control:{...account.service_control,
  order_isolation:{history_status:"CONFLICT", history_shared_conflict:false}}}), true);
for (const review of [{history_status:"CONFLICT"}, {history_shared_conflict:true}, {shared_dependency:"RECOVERY_SHARED_CONFLICT"}]) {
  const blocked = {...account, service_control:{...account.service_control, order_isolation:review}};
  assert.equal(independentReviewAvailable(blocked), false);
  assert.match(accountStatusLabel(blocked, "en"), /Shared account conflict/);
}
const render = require("react-dom/server").renderToStaticMarkup;
const checking = {...account, service_control:{...account.service_control, order_isolation:{history_status:"CHECKING", held_count:1}}};
assert.equal(target.exports.accountStatusTone(checking), "ok");
checking.service_control.order_isolation.history_status = "RETRY_PENDING";
assert.match(render(require("react").createElement(target.exports.AccountRecovery, {account:checking, language:"zh"})), /1 笔历史订单仍待核对/);
checking.service_control.order_isolation.history_status = "CHECKING";
const html = render(require("react").createElement(target.exports.AccountRecovery, {account:checking, language:"zh"}));
assert.match(html,/1 笔历史订单正在后台核对/);
assert.match(html,/新订单会单独核验/);
assert.doesNotMatch(html,/已为 1 笔订单保留/);
for (const patch of [{active_stop:"EMERGENCY"},{active_stop:"MAINTENANCE"},{account_sync_ready:false},{gateway_stopped:true},{stopped:true},
    {send_control:"STOP"},{personal_review_ready:false},{economic_restore_complete:true}]) {
  const blocked = {...account, service_control:{...account.service_control, ...patch}};
  assert.equal(independentReviewAvailable(blocked), false);
  assert.equal(accountStatusLabel(blocked, "en"), "Running · Trading restricted");
}
assert.doesNotMatch(label(["private-id", "constructor"], "en"), /private|constructor/);
console.log("PASS recovery display in both languages, conflicts and missing evidence separately");
