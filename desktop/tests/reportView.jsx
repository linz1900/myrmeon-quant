// Exercise the actual component, React Query and refresh provider with synthetic IPC.
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RefreshProvider, useRefreshSettings } from "../src/refresh";
import { StrategyCenterPage } from "../src/pages/StrategyCenter";
import { t } from "../src/i18n";

import themeCss from "../src/styles.css?inline";
import researchCss from "../src/pages/research/strategyCenter.css?inline";

const style = document.createElement("style");
style.textContent = themeCss + researchCss;
document.head.append(style);
const result = document.querySelector("output");
const root = document.querySelector("#app");
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const label = key => t("en", key);
const button = text => [...root.querySelectorAll("button")].find(b => b.textContent.trim() === text && !b.disabled);
const has = text => root.textContent.includes(text);
const check = (ok, message) => { if (!ok) throw Error(message); };
async function waitFor(get, name) {
  for (let i = 0; i < 150; i++) {
    const value = get();
    if (value) return value;
    await sleep(20);
  }
  throw Error("Timed out waiting for " + name);
}
const click = async text => (await waitFor(() => button(text), text)).click();
const client = new QueryClient();
let refresh, release, linked = false, title = "first", digest = "a".repeat(64);
let details = 0, reads = 0, linkReads = 0, failed = false, failLinks = true;
const actions = [];
let firstVisit = false, listFault = false, unexpectedSubmit = false;
let coverage = false, savedSummary, reportFault, changeLanguage;
const resultFields = () => ({ state: "SUCCEEDED", outcome_status: "COMPLETE",
  result_may_be_presented_as_complete: coverage,
  result_verdict: coverage === true ? "COMPLETE" : coverage === false ? "INCOMPLETE_COVERAGE" : "COVERAGE_UNKNOWN",
});
const task = "task-" + "a".repeat(24);
window.__TAURI_INTERNALS__ = { async invoke(cmd, args) {
  if (firstVisit && !["research_runs","research_strategies","research_pending","research_experiments","research_reports","research_report"].includes(cmd)) unexpectedSubmit = cmd;
  switch (cmd) {
    case "research_strategies":
      if (listFault) throw Error("private diagnostic");
      if (firstVisit) return { strategies: [] };
      return { strategies: ["v10", "v1"].map((version, i) => ({
        strategy_id: "alpha", strategy_version: version, strategy_ref: "ref-" + i,
        latest_registration: i === 1, registered_at_ns: String(i + 1),
      })) };
    case "research_runs":
      if (linked && !release) await new Promise(resolve => { release = resolve; });
      return { runs: linked ? [{ strategy_id: "alpha", task_id: task, ...resultFields() }] : [] };
    case "research_reports": {
      if (firstVisit) return {offset: 0,limit:400,total:0,reports:[],diagnostics:{}};
      reads++;
      const { offset, limit, taskIds, strategyId } = args;
      if (offset) { failed = true; throw Error("page failed"); }
      const matches = !strategyId || taskIds.includes(task);
      return { offset, limit, diagnostics: {}, total: matches ? limit + 1 : 0,
        reports: matches ? [{ id: "A.md", sha256: digest, title, task_ids: [task] }] : [] };
    }
    case "research_report_md":
      details++;
      if (args.sha256 !== digest) throw Error("report changed");
      return { ...args, markdown: "fixture preview", task_ids: [] };
    case "research_report_copy":
    case "research_report_export":
      actions.push([cmd, args]);
      return cmd === "research_report_copy" ? { copied: true } : { saved: false };
    case "research_result_export":
      savedSummary = args;
      return { saved: true, path: "simulated" };
    case "research_pending":
      return { pending: [], after: null, invalid: 0 };
    case "research_report":
      if (reportFault) throw { code: reportFault, detail: "raw-detail" };
      return { task: { task_id: task, task_type: "BACKTEST", ...resultFields() },
        report: { report_sha256: digest, outcome: { status: "COMPLETE" }, study_outcome: "FILLED",
          equity_summary: { return_fraction: "0.25" } }, series: null };
    case "research_experiments":
      if (args.action === "series" && args.input.run_id === "c".repeat(64))
        return {status: "fixture result", summary:{paper:{fills:2}}};
      if (args.input.source) return { experiments: [{ source: "NATIVE", status: "SUCCEEDED",
        result: resultFields().result_verdict, task_id: task, created_at_ns: "1000" }], before: null };
      linkReads++;
      if (args.input.report_sha256 !== digest || args.input.report_id !== "A.md") throw Error("wrong revision");
      if (args.input.before && failLinks) throw Error("link page failed");
      return { experiments: [{ experiment_id: "example", hypothesis: "experiment fixture" }],
        before: { id: "example", created_at_ns: "100" } };
    default: throw Error("unexpected command " + cmd);
  }
} };
function App() {
  refresh = useRefreshSettings();
  const [language, setLanguage] = useState("en");
  changeLanguage = setLanguage;
  return <StrategyCenterPage language={language} />;
}
async function run() {
  createRoot(root).render(<QueryClientProvider client={client}><RefreshProvider><App /></RefreshProvider></QueryClientProvider>);
  const row = await waitFor(() => root.querySelector("tbody tr"), "strategy");
  check(row.cells[1].textContent === "v1", "registration order in list");
  row.click();
  await waitFor(() => has(label("noStrategyReports")), "honest empty state");
  check(has(label("latestVersion") + " · v1"), "registration order in detail");
  await click(label("tabReports"));
  await waitFor(() => button("first"), "unfiltered list");
  linked = true;
  await click(label("tabStrategies"));
  await waitFor(() => release, "delayed runs");
  await sleep(100);
  check(has(label("loading")) && !has(label("noStrategyReports")), "false empty while runs pending");
  release();
  await waitFor(() => button("first"), "task-only match");
  await click(label("experimentNext"));
  await waitFor(() => failed && root.querySelector('[role="alert"]'), "related page failure");
  await click(label("experimentPrevious"));
  await waitFor(() => button("first"), "previous related page");
  await waitFor(() => !client.isFetching(), "previous page refresh");
  title = "revised";
  digest = "b".repeat(64);
  refresh.refreshVisible();
  await click("revised");
  await waitFor(() => has("fixture preview") && has("experiment fixture"), "preview and links");
  const revision = root.querySelector(".split-detail .report-reference");
  check(revision && !revision.open && revision.textContent.includes(digest), "original report digest in details");
  await click(label("copyReport"));
  await click(label("exportReport"));
  await waitFor(() => actions.length === 2, "both actions");
  await sleep(50);
  check(!has(label("exportedTo")) && !button(label("revealExport")) && has("fixture preview"), "cancel notice or preview");
  check(actions.every(([, args]) => args.id === "A.md" && args.sha256 === digest), "action revision");
  root.querySelector(".split-detail").querySelectorAll("button").forEach(b => {
    if (b.textContent === label("experimentNext")) b.click();
  });
  await waitFor(() => root.querySelector(".split-detail .error"), "link failure");
  failLinks = false;
  await click(label("experimentPrevious"));
  await waitFor(() => has("experiment fixture"), "previous experiment page");
  failed = false;
  await click(label("experimentNext"));
  await waitFor(() => failed && root.querySelector(".split-list .error"), "catalog failure");
  await click(label("experimentPrevious"));
  await waitFor(() => button("revised"), "previous catalog page");
  await click(label("tabStrategies"));
  await waitFor(() => root.querySelector(".split-detail .report-list"), "return");
  const oldReads = reads, oldDetails = details, oldLinks = linkReads;
  title = "periodic update";
  refresh.setIntervalMs(5000);
  await waitFor(() => refresh.intervalMs === 5000, "timer");
  await sleep(5300);
  check(reads > oldReads && !!button(title), "visible reports did not refresh");
  refresh.refreshVisible();
  await sleep(100);
  check(details === oldDetails && linkReads === oldLinks, "hidden detail or link refresh");
  check(has("SUCCEEDED") && has("INCOMPLETE_COVERAGE"), "strategy result");
  await click(label("open"));
  const panel = () => root.querySelector('article[aria-labelledby="report-title"]');
  const shown = code => [...root.querySelectorAll("td")].some(cell => cell.textContent === code)
    && [...(panel()?.querySelectorAll("*") ?? [])].some(el => el.textContent === code);
  await waitFor(() => shown("INCOMPLETE_COVERAGE"), "incomplete timeline and detail");
  check(!panel().textContent.includes("25.0000%"), "unverified return");
  const selectedRun = root.querySelector(".experiment-list button[aria-current=true]");
  check(selectedRun?.textContent === task && selectedRun.closest("tr").cells[3].textContent === "INCOMPLETE_COVERAGE",
    "selected run and coverage verdict must remain visible together");
  check(!panel().querySelector(".report-reference").open, "digest should start collapsed");
  const tools = root.querySelector("details.backtest-tools");
  check(tools && !tools.open, "advanced tools must start closed");
  tools.querySelector("summary").click();
  const [lookup, estimate] = tools.querySelectorAll(":scope > details");
  check(!lookup.open && !estimate.open, "independent tool panels");
  lookup.querySelector("summary").click();
  const input = lookup.querySelector("input");
  const typeId = id => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, id);
    input.dispatchEvent(new Event("input", {bubbles:true}));
  };
  typeId("abc");
  await waitFor(() => lookup.querySelector('[role="status"]'), "short ID hint");
  check(lookup.querySelector("button").disabled, "invalid ID");
  typeId("c".repeat(64));
  await click("View results");
  await waitFor(() => lookup.textContent.includes("fixture result"), "existing run");
  check(!lookup.querySelector("pre").closest("details").open, "raw results collapsed");
  estimate.querySelector("summary").click();
  const rules = estimate.querySelector("textarea");
  check(!rules.closest("details").open && !rules.checkVisibility(), "rules hidden by default");
  rules.closest("details").querySelector("summary").click();
  check(rules.checkVisibility() && JSON.parse(rules.value).evidence === "NEXT_BOOK", "editable rules");
  const colors = theme => {
    document.documentElement.dataset.theme = theme;
    // Virtual time can leave CSS transitions at their first frame.
    rules.getAnimations().forEach(animation => animation.finish());
    const {color, backgroundColor} = getComputedStyle(rules);
    check(color !== backgroundColor, "rules text contrast");
    return backgroundColor;
  };
  check(colors("light") !== colors("dark"), "rules background must follow theme");
  tools.querySelector("summary").click();
  await click(label("exportResultSummary"));
  await waitFor(() => savedSummary, "summary IPC");
  check(savedSummary.taskId === task && savedSummary.sha256 === digest &&
    savedSummary.verdict === "INCOMPLETE_COVERAGE", "summary identity");
  for (const flag of [null, true]) {
    await waitFor(() => !client.isFetching(), "prior report refresh");
    coverage = flag;
    refresh.refreshVisible();
    await waitFor(() => shown(resultFields().result_verdict), "updated verdict");
  }
  check(panel().textContent.includes("25.0000%"), "verified return missing");
  refresh.setIntervalMs(0);
  for (const [code, key] of [
    ["NATIVE_REPORT_UNVERIFIED", "reportUnverified"],
    ["NATIVE_REPORT_UNAVAILABLE", "reportUnavailable"],
    ["NATIVE_REPORT_CHANGED", "reportChanged"],
    ["NATIVE_REPORT_INDEX_MISMATCH", "reportIndexMismatch"],
  ]) {
    reportFault = code;
    await client.invalidateQueries({queryKey: ["report", task]});
    for (const lang of ["en", "zh"]) {
      changeLanguage(lang);
      const message = t(lang, key);
      check(message !== key, "missing translation " + key);
      await waitFor(() => panel()?.querySelector('[role="alert"]')?.textContent === message, code + " " + lang);
      check(!/FaultError|raw-detail|NATIVE_REPORT_|25\.0000%/.test(panel().textContent), "raw fault or stale result");
      check(!panel().textContent.includes(t(lang, "exportResultSummary")), "stale report export");
    }
  }
  reportFault = undefined;
  changeLanguage("en");
  await client.invalidateQueries({queryKey: ["report", task]});
  await waitFor(() => panel()?.textContent.includes("25.0000%"), "verified report after refresh");
  firstVisit = true;
  listFault = true;
  await click(label("tabStrategies"));
  await waitFor(() => has(label("strategyReadFailed")), "strategy failure");
  check(!has(label("noStrategies")) && !has("private diagnostic"), "failed list presented as empty or raw");
  listFault = false;
  await click(label("reloadList"));
  await click(label("firstBacktest"));
  await waitFor(() => button(label("runExample")), "sample setup");
  check(!unexpectedSubmit, "opening an example must not submit a run " + unexpectedSubmit);
  changeLanguage("zh");
  await click(t("zh", "tabReports"));
  await click(t("zh", "viewBacktests"));
  await waitFor(() => button(t("zh", "newBacktest")), "open backtests from empty reports");
  check(!button(t("zh", "runExample")), "normal navigation opened the sample");
  result.textContent = "PASS";
}
run().catch(error => { result.textContent = String(error); });
