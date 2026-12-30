// Static React renders with synthetic query state. No desktop or lane files.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { createElement } = require("react");
const { renderToStaticMarkup } = require("react-dom/server");
const { QueryClient, QueryClientProvider, IsRestoringProvider } = require("@tanstack/react-query");
const ts = require("typescript");

function load(file, imports = {}) {
  const source = readFileSync(join(__dirname, "../src", file), "utf8");
  const code = ts.transpileModule(source, { compilerOptions: {
    target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX,
  }}).outputText;
  const out = {};
  new Function("require", "exports", code)(id => imports[id] ?? require(id), out);
  return out;
}

const api = load("api.ts", {
  "./fundingApi": {}, "@tauri-apps/api/core": { invoke: async (name, args) => ({ name, args }) },
});
const { LaneFaultPanel, LaneFaultSnapshot } = load("pages/lane/LaneFaultPanel.tsx", {
  "../../api": api, "../../i18n": load("i18n.ts"),
});
const client = new QueryClient();
const render = (component, laneId = "A", language = "en") => renderToStaticMarkup(
  // Render seeded query states without simulating a fresh mount's optimistic fetch.
  createElement(QueryClientProvider, { client }, createElement(IsRestoringProvider, { value: true },
    createElement(component, { laneId, language }))));

async function check() {
  assert.deepEqual(await api.laneFaults("A"), { name: "lane_faults", args: { laneId: "A" } });
  const closed = render(LaneFaultPanel);
  assert.match(closed, /current prepared run.*saved history/);
  assert.doesNotMatch(closed, /<details[^>]* open/);
  assert.equal(client.getQueryCache().getAll().length, 0);

  const queryKey = ["lane-faults", "A"];
  const event = { source: "journal", kind: "write", phase: "commit", reason: "failed",
    observed_at_ns: "1700000000123999999", mode: "PAPER", scope: "test" };
  const data = { mode: "PAPER", scope: "test", logical_run: "run-123", files_read: 1, partial: true,
    run: Array.from({ length: 31 }, (_, i) => ({ ...event, attribution: "RUN", logical_run: "run-123", event_id: "evt-" + i })),
    shared: [{ ...event, attribution: "SHARED", logical_run: null, event_id: "shared-1" }] };
  client.setQueryData(queryKey, data);
  const html = render(LaneFaultSnapshot);
  assert.match(html, /Incomplete diagnostics.*This run.*evt-29.*Shared faults.*shared-1/);
  assert.match(html, /2023-11-14 22:13:20.123 UTC/);
  assert.doesNotMatch(html, /evt-30/);
  assert.match(render(LaneFaultSnapshot, "A", "zh"), /诊断记录不完整.*本次运行.*共享故障/);
  const other = render(LaneFaultSnapshot, "B");
  assert.match(other, /role="status"/);
  assert.doesNotMatch(other, /run-123|shared-1/);

  await assert.rejects(client.fetchQuery({ queryKey, queryFn: async () => { throw Error("read failure"); } }));
  assert.equal(client.getQueryData(queryKey).logical_run, "run-123");
  const failed = render(LaneFaultSnapshot);
  assert.match(failed, /Could not read diagnostics/);
  assert.doesNotMatch(failed, /run-123|shared-1/);
  client.setQueryData(queryKey, { ...data, files_read: 0, run: [], shared: [] });
  assert.match(render(LaneFaultSnapshot), /Files read 0.*Incomplete diagnostics.*No matching records read/);
  client.clear();
  console.log("Lane fault render checks passed");
}
check().catch(error => { console.error(error); process.exitCode = 1; });
