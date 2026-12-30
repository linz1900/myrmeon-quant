import { testPublicFeeds } from "./publicFeeds";
import { testImports } from "./marketImports";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { StrategyCenterPage } from "../src/pages/StrategyCenter";
import { NewBacktest } from "../src/pages/research/NewBacktest";
import { CapturePage } from "../src/pages/Capture";
import { routeFromHash } from "../src/workbenchRoute";
import { SettingsPage } from "../src/pages/Settings";
import "../src/styles.css";

const app = document.querySelector("#app");
const root = createRoot(app);
const client = new QueryClient();
const render = (language, library = false) => root.render(<QueryClientProvider client={client}>
  {library ? <StrategyCenterPage language={language} /> : routeFromHash(window.location.hash).panel === "local"
    ? <CapturePage language={language} initialLocal /> : <SettingsPage language={language} />}
</QueryClientProvider>);
const disclosure = () => app.querySelector(".settings-general .local-instruments > button");
const find = selector => app.querySelector(".local-markets")?.querySelector(selector);
const has = text => app.textContent.includes(text);
const current = () => find(".market-view")?.dataset.marketId;
const mode = op => find('.market-modes [data-operation="' + op + '"]')?.textContent ?? "";
const reload = () => find("button.market-reload").click();
const empty = () => !find(".market-view, .market-details, .market-list [data-market-id]");
const check = (ok, message) => { if (!ok) throw Error(message); };
const tick = () => new Promise(resolve => setTimeout(resolve, 20));
async function waitFor(condition, message) {
  for (let i = 0; i < 120; i++) {
    if (condition()) return;
    await tick();
  }
  throw Error(message);
}

const pin = "a".repeat(64);
const ready = { supported: true, configured: true, authorized: true, ready: true, reason: "READY" };
const absent = { ...ready, configured: false, ready: false, reason: "NOT_CONFIGURED" };
const live = { supported: false, configured: false, authorized: false, ready: false, reason: "LOCAL_ONLY" };
function market(id, venue, profile) {
  return {
    id, venue, listing: "BTC-USD",
    native: null, base: "BTC", quote: "USD", status: "FRESH",
    revision: "4", as_of_ns: "1700000000123456789", model: "SPOT", terms_sha256: "b".repeat(64),
    operations: { OBSERVE: ready, BACKTEST: profile, PAPER: profile, LIVE: live },
  };
}
const data = {
  schema: "local-market-capabilities/1", scope: "PAPER",
  capabilities_sha256: pin, catalog_sha256: "c".repeat(64),
  markets: [
    { ...market("One", "East", ready), native: "XBTUSD" },
    market("Two", "North", absent),
    market("Three", "South", { ...ready, ready: false, reason: "FEE_UNAVAILABLE" }),
    { ...market("Four", "West", { ...ready, ready: false, reason: "DELIVERY_UNAVAILABLE" }),
      listing: "Cash-FX", base: "EUR", quote: "JPY" }],
};
let response = () => data;
const calls = [], unexpected = [], studies = [];
let study;
window.__TAURI_INTERNALS__ = { async invoke(method, args) {
  if (method === "market_overview") return {schema:"market-overview/1", discovery_errors: [], accounts_error:null,
    local_error:null, markets:[],sources:[]};
  if (method === "research_pending") return { pending: [], invalid: 0, after: null };
  if (method === "research_local_study") {
    studies.push(args.input);
    return study(args.input);
  }
  if (method === "research_strategies") return { strategies: [] };
  if (method === "settings_preferences") return { preferences: {} };
  if (method === "settings_snapshot") return { proxy: { value: "direct" } };
  if (method !== "research_local_markets") { unexpected.push(method); throw Error(method); }
  if (Object.keys(args).join() !== "input") unexpected.push("invalid wrapper");
  calls.push(args.input);
  return response();
} };

async function select(id) {
  find('.market-list button[data-market-id="' + id + '"]').click();
  await waitFor(() => current() === id, "selection " + id);
}
async function search(value, id) {
  const input = find(".market-search input");
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
  await waitFor(() => {
    const rows = app.querySelectorAll(".local-markets .market-list button[data-market-id]");
    return id ? rows.length === 1 && rows[0].dataset.marketId === id && current() === id : rows.length === 4;
  }, "filter " + value);
}

async function exercise() {
  render("en", true);
  await waitFor(() => app.querySelector(".strategy-nav"), "strategy library");
  const tabs = [...app.querySelectorAll('[role="tab"]')];
  check(tabs.length === 5 && !tabs.some(tab => /Markets|Local instruments/.test(tab.textContent)), "obsolete tab");
  render("en");
  await waitFor(disclosure, "general settings");
  await tick();
  check(!calls.length && !app.querySelector(".local-markets") && disclosure().textContent.includes("Local instruments"), "unexpected discovery on mount");
  disclosure().click();
  await waitFor(() => routeFromHash(window.location.hash).panel === "local", "market shortcut");
  render("en");
  await waitFor(current, "first open");
  await tick();
  check(calls.length === 1 && !Object.keys(calls[0]).length, "first read");
  check(find(".market-reload").textContent === "Reload", "English reload");
  await select("One");
  for (const [op, name] of Object.entries({
    OBSERVE: "Market data", BACKTEST: "Backtesting", PAPER: "Paper trading", LIVE: "Live trading",
  })) {
    check(mode(op).includes(name) && mode(op).includes(op === "LIVE" ? "Not supported" : "Available"), op);
  }
  for (const [query, id] of [["eur", "Four"], ["North", "Two"], ["JPY", "Four"],
      ["XBTUSD", "One"], ["Three", "Three"], ["", null]]) {
    await search(query, id);
  }
  for (const [id, reason] of [["Three", "Fee schedule unavailable"], ["Four", "Settlement date unavailable"]]) {
    await select(id);
    check(mode("OBSERVE").includes("Available") && mode("PAPER").includes(reason), id + " readiness");
  }
  await select("Two");
  check(mode("PAPER").includes("Not configured"), "missing simulation");
  app.style.width = "340px";
  find(".market-details summary").click();
  await waitFor(() => find(".market-details tbody"), "details");
  const rows = find(".market-details tbody").rows;
  const flags = row => [...row.querySelectorAll("td[data-value]")].map(cell => cell.dataset.value).join();
  check(rows.length === 4 && flags(rows[2]) === "true,false,true,false"
    && flags(rows[3]) === "false,false,false,false", "independent flags");
  const details = find(".market-details").textContent;
  check(["1700000000123456789", pin, data.catalog_sha256, data.markets[1].terms_sha256]
    .every(text => details.includes(text)), "exact cut and digests");
  const panel = app.querySelector(".local-markets");
  check(panel.scrollWidth <= panel.clientWidth, "narrow layout overflow");
  render("zh");
  await waitFor(() => mode("PAPER").includes("模拟交易") && mode("PAPER").includes("未配置"), "translation");
  check(calls.length === 1 && current() === "Two", "selection reset or extra call");
  check(find(".market-reload").textContent === "重新加载", "Chinese reload");
  reload();
  await tick();
  await waitFor(() => calls.length === 2 && current() === "Two", "recheck selection");
  check(calls[1].expected_sha256 === pin, "recheck pin");

  let finish;
  response = () => new Promise(resolve => { finish = resolve; });
  reload();
  await waitFor(() => finish && empty(), "old results visible while loading");
  check(app.querySelector(".md-local-view h2").textContent === "本地标的", "Chinese local data");
  app.querySelector(".md-local-view > button").click();
  await waitFor(() => !app.querySelector(".local-markets"), "collapsed instruments still mounted");
  check(calls.length === 3 && calls[2].expected_sha256 === pin, "extra call while hidden");
  response = () => { throw { code: "LOCAL_MARKETS_NOT_CONFIGURED", detail: "private" }; };
  await waitFor(() => app.querySelector(".md-local"), "overview");
  app.querySelector(".md-local").click();
  await waitFor(() => has("暂无本地市场"), "missing catalog");
  finish({ ...data, capabilities_sha256: "e".repeat(64) });
  await tick();
  check(empty() && has("暂无本地市场") && !has("private") && calls.length === 4
    && !Object.keys(calls[3]).length, "late reply, raw error or old pin");
  response = () => data;
  reload();
  await waitFor(current, "retry");
  await select("Two");
  await search("North", "Two");
  const fresh = { ...data, capabilities_sha256: "d".repeat(64), markets: data.markets.slice(2) };
  const stale = () => { throw { code: "LOCAL_MARKETS_STALE", detail: "private" }; };
  let before = calls.length;
  response = () => calls.length === before + 1 ? stale() : new Promise(resolve => { finish = resolve; });
  reload();
  await waitFor(() => calls.length === before + 2 && empty(), "old results visible during automatic reload");
  check(calls[before].expected_sha256 === pin && !Object.keys(calls.at(-1)).length, "read-only retry");
  finish(fresh);
  await waitFor(() => current() === "Three" && has("市场设置已变更，已重新加载。"), "new catalog");
  check(!find(".market-search input").value && !has(pin) && !has("private") &&
    !find('[data-market-id="Two"]') && has(fresh.capabilities_sha256), "stale selection, filter or digest");
  render("en");
  await waitFor(() => has("Market settings changed. Markets reloaded."), "bilingual reload notice");
  await select("Four");
  check(!has("Market settings changed"), "notice did not clear on selection");
  response = () => fresh;
  reload();
  await tick();
  await waitFor(() => calls.length === before + 3 && current() === "Four", "fresh pin recheck");
  check(calls.at(-1).expected_sha256 === fresh.capabilities_sha256, "did not adopt fresh digest");

  // A mismatched success must follow the same path as the bridge refusal.
  before = calls.length;
  response = () => data;
  reload();
  await waitFor(() => current() === "One" && calls.length === before + 2, "mismatched success");
  check(calls[before].expected_sha256 === fresh.capabilities_sha256 && !Object.keys(calls.at(-1)).length,
    "mismatched success did not trigger exactly one unpinned read");
  render("zh");
  await waitFor(() => find(".market-reload").textContent === "重新加载", "return to Chinese");
  before = calls.length;
  response = stale;
  reload();
  await waitFor(() => has("市场设置已变更，请重新加载。"), "repeated stale response");
  await tick();
  check(empty() && !has(pin) && calls.length === before + 2 && !Object.keys(calls.at(-1)).length,
    "retry loop or stale data after failed reload");
  const invalid = structuredClone(data);
  invalid.markets[1].operations.LIVE = ready;
  response = () => invalid;
  reload();
  await waitFor(() => has("无法验证市场信息"), "unsafe live capability");
  check(empty() && !Object.keys(calls.at(-1)).length, "invalid snapshot reused");
  check(!unexpected.length && calls.every(args => Object.keys(args).every(key => key === "expected_sha256")),
    "unexpected IPC " + unexpected.join());
}
async function localData() {
  const source = (id, venue, provider, data_source, profile = ready) => ({
    ...market(id, venue, profile), model: "cash-spot/1", name: "Bitcoin", native: "XBTUSD", provider, data_source,
  });
  const catalog = { ...data, schema: "local-market-capabilities/2", markets: [
    source("main", "East", "Local", "btc"),
    source("alt", "East", "Archive X", "archive-x"),
    source("observe", "North", "Archive X", "archive-x", absent),
    source("deep", "East", "Archive X", "archive-x-depth"),
  ] };
  const draw = language => root.render(<QueryClientProvider client={client}>
    <NewBacktest language={language} notify={() => unexpected.push("notice")} onAccepted={() => unexpected.push("queue")} />
  </QueryClientProvider>);
  const get = selector => app.querySelector(".local-data " + selector);
  const rows = () => [...app.querySelectorAll(".local-data .market-list button")];
  const ids = () => rows().map(row => row.dataset.marketId).join();
  const action = op => get('[data-operation="' + op + '"]');
  const selectRow = async id => {
    get('.market-list button[data-market-id="' + id + '"]').click();
    await waitFor(() => get(".local-selected")?.dataset.marketId === id, "select " + id);
  };
  const filter = async (selector, value, expected) => {
    const input = get(selector);
    if (input.tagName === "SELECT") {
      input.value = value;
      input.dispatchEvent(new Event("change", { bubbles: true }));
    } else {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    }
    await waitFor(() => ids() === expected && !get(".local-selected, .local-result"), "filter " + value);
  };
  const start = calls.length;
  app.style.width = "";
  response = () => catalog;
  draw("en");
  await waitFor(() => app.querySelector(".new-backtest > button"), "new backtest");
  app.querySelector(".new-backtest > button").click();
  const tabs = () => [...app.querySelectorAll(".new-backtest [role=radio]")];
  await waitFor(() => tabs().length === 3, "setup choices");
  check(tabs().map(tab => tab.textContent).join() === "Packaged example,Local data,Custom"
    && calls.length === start && has("Run synthetic example"), "old setup changed");
  tabs()[1].click();
  await waitFor(() => rows().length === 4, "open search");
  check(calls.length === start + 1 && !get(".local-selected") && !action("OBSERVE") && !studies.length,
    "implicit choice or run");
  const all = ids();
  await filter("input", "Archive X", "alt,observe,deep");
  await filter("input", "bitcoin", all);
  await filter("input", "XBTUSD", all);
  check(rows().every(row => row.textContent.includes("XBTUSD")), "native symbol missing");
  await filter("input", "BTCUSD", all);
  await filter("input", "archive-x-depth", "deep");
  await filter("input", "", all);
  const bySource = 'select[aria-label="Data source"]', byVenue = 'select[aria-label="Venue"]';
  await filter(bySource, "archive-x", "alt,observe");
  await filter(byVenue, "North", "observe");
  await selectRow("observe");
  check(!action("BACKTEST") && has("Not configured") && action("OBSERVE"), "observe only");
  const values = { samples: null, spread: null, ema_fast: null, ema_slow: null, trades: null, fees: null,
    equity: null, pnl: null, pending: null, quote: "USD" };
  study = ({market_id, operation}) => ({ ...values, market_id, operation, status: "FRESH", samples: 4,
    spread: "0.01", ema_fast: "1.20", ema_slow: "1.10" });
  action("OBSERVE").click();
  await waitFor(() => has("1.20 USD") && has("0.01 USD"), "observe");
  await filter(bySource, "", "observe");
  await filter(byVenue, "East", "main,alt,deep");
  await filter(bySource, "archive-x-depth", "deep");
  await selectRow("deep");
  check(action("BACKTEST").textContent === "Run backtest" && has("configured strategy")
    && !app.querySelector(".new-backtest > .primary"), "direct run label and temporary results");
  app.style.width = "340px";
  study = ({market_id, operation}) => ({ ...values, market_id, operation, status: "PENDING",
    trades: 3, fees: "0.00012", pending: 2, pnl: "-1.0200", equity: "10" });
  action("BACKTEST").click();
  await waitFor(() => has("Pending settlement") && has("0.00012 USD") && has("-1.0200 USD"), "pending costs");
  const local = app.querySelector(".local-data");
  check(local.scrollWidth <= local.clientWidth, "narrow study overflow");
  app.style.width = "";
  check(!has("Backtest complete") && !has("Live trading") && !has("Paper trading"), "wrong mode");
  draw("zh");
  await waitFor(() => has("待交收") && has("手续费") && has("本地数据"), "Chinese results");
  check(studies.length === 2 && studies[0].market_id === "observe" && studies[1].market_id === "deep"
    && studies.every(row => row.expected_sha256 === pin), "wrong source or digest");
  const before = calls.length;
  const legacy = structuredClone(data);
  legacy.markets[1].venue = "East";
  legacy.markets[1].listing = "BTC-CASH";
  response = () => ({ ...legacy, capabilities_sha256: "e".repeat(64) });
  study = () => { throw { code: "LOCAL_MARKETS_STALE", detail: "private" }; };
  action("BACKTEST").click();
  await waitFor(() => has("本地数据已变更") && ids() === "One,Two,Three,Four", "stale");
  await tick();
  check(calls.length === before + 1 && !Object.keys(calls.at(-1)).length && studies.length === 3
    && !get(".local-selected, .local-result") && !has("private") && !get("input").value, "stale run or choice");
  await filter('select[aria-label="数据源"]', "Default", "One,Two,Three,Four");
  check(rows()[0].textContent.includes("BTC-USD") && rows()[1].textContent.includes("BTC-CASH"),
    "different listings not distinguished");
  await selectRow("One");
  study = ({market_id, operation}) => ({ ...values, market_id, operation, status: "COMPLETE",
    trades: 1, fees: "0", pending: 0, pnl: "0", equity: "10" });
  action("BACKTEST").click();
  await waitFor(() => has("回测完成") && has("0 USD"), "legacy default");
  check(studies.at(-1).expected_sha256 === "e".repeat(64), "old digest");
  let reject;
  study = () => new Promise((_, fail) => { reject = fail; });
  action("BACKTEST").click();
  await waitFor(() => reject && action("BACKTEST").disabled, "in-flight");
  tabs()[0].click();
  await waitFor(() => !app.querySelector(".local-data"), "unmounted");
  reject({ code: "LOCAL_MARKETS_STALE", detail: "private" });
  await tick();
  check(calls.length === before + 1 && studies.length === 5 && !unexpected.length, "hidden refresh or unexpected IPC");
}
exercise().then(localData).then(() => testPublicFeeds({ root, app, waitFor, check, tick })).then(() => testImports({ root, app, waitFor, check, tick })).then(() => { document.querySelector("output").textContent = "PASS"; })
  .catch(error => { document.querySelector("output").textContent = error.stack || String(error); });
