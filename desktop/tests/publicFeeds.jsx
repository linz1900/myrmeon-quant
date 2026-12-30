import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { CapturePage } from "../src/pages/Capture";

export async function testPublicFeeds({ root, app, waitFor, check, tick }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const render = language => root.render(<QueryClientProvider client={client}>
    <CapturePage key="public" language={language} />
  </QueryClientProvider>);
  const get = selector => app.querySelector(selector);
  const has = text => app.textContent.includes(text);
  const tab = n => app.querySelectorAll(".tabs .tab")[n].click();
  const action = name => get('[data-action="' + name + '"]');
  const calls = [], bad = [];
  const source_id = "adapter:binance-spot", instrument = "BTCUSDT";
  const start_ns = "1741302100123456789", end_ns = "1741302100987654321";
  const item = { id: source_id, venue: "Binance", product: "SPOT", symbol: null };
  const receipt = { receipt_sha256: "a".repeat(64), raw_sha256: "b".repeat(64), revision: 1, trashed: false,
    status: "NORMALIZED", source_id, instrument, provider: "Public", source: source_id, symbol: instrument,
    venue: "Binance", listing: instrument, format: "csv", rows: 2, field_count: 1, mapped_count: 1,
    bytes: 100, first_ns: start_ns, last_ns: end_ns, integrity: "VERIFIED", usable: false };
  const op = (reason, next_action, authorized = true) => ({ supported: true, configured: true, authorized,
    ready: false, reason, next_action });
  let scope, state, lost = false;
  const datasets = [];
  window.__TAURI_INTERNALS__ = { async invoke(method, { input } = {}) {
    if (method === "market_overview") {
      scope = input;
      const symbol = input?.instrument ?? null;
      return structuredClone({ schema: "market-overview/1", discovery_errors: [], local_error: null, accounts_error: null,
        markets: [{ ...item, symbol, kind: "adapter", sources: [source_id], accounts: [],
          operations: { OBSERVE: symbol ? op("NOT_SUBSCRIBED", "SUBSCRIBE") : op("SELECT_INSTRUMENT", "SELECT_INSTRUMENT"),
            PAPER: op("PAPER_PERMISSION_REQUIRED", "CHECK_ACCESS", false),
            BACKTEST: input?.start_ns ? op("COVERAGE_MISSING", "IMPORT_DATA") : op("SELECT_PERIOD", "SELECT_PERIOD"),
            LIVE: op("NO_AUTHORIZATION", "CHECK_ACCESS", false) } }],
        sources: [{ ...item, symbol, kind: "public", name: "binance-spot", provider: "Binance", transport: ["WS"],
          fields: ["TRADE", "DEPTH"], depths: [1, 5], status: "NOT_SUBSCRIBED", as_of_ns: null,
          subscribable: true, subscriptions: state ? [state] : [] }], datasets });
    }
    if (method === "captures_list") return { captures: [], warnings: [] };
    if (method === "market_imports" && ["list", "fields"].includes(input.action))
      return { items: input.action === "list" ? [receipt] : [], next_offset: null };
    if (method !== "market_subscription") { bad.push(method); throw Error(method); }
    calls.push(input.action);
    if (Object.keys(input).sort().join() !== "action,channels,consumer,depth,instrument,source_id" ||
        input.consumer !== "desktop" || input.channels.join() !== "TRADE,DEPTH" || input.depth !== 5 ||
        input.source_id !== source_id || input.instrument !== instrument) bad.push(input);
    if (lost) throw Error("private failure");
    if (input.action === "RECORD") state = { ...input, attached: ["reader-1"], paused: [], phase: "RECEIVING",
      events: 2, gaps: 0, reconnects: 0, recording: false, recorded_events: 0, recorded_bytes: 0, limit_bytes: 4096,
      last_received_at_ns: end_ns, latest: { channel: "TRADE", payload: { price: "75123", qty: "0.5" } } };
    if (input.action === "PAUSE") state.paused = ["desktop"];
    if (input.action === "RESUME") state.paused = [];
    if (input.action === "STOP") state.attached = ["reader-1"];
    if (input.action === "RECORD") state.recording = true;
    if (input.action === "STOP_RECORD") {
      state.recording = false;
      datasets.push({ kind: "capture", capture_id: "test-session", source_id, instrument, start_ns, end_ns,
        channels: input.channels, events: 2, gaps: 1, integrity: "VERIFIED", usable: false });
    }
    return structuredClone(state);
  } };
  render("en");
  await waitFor(() => has("Recording supported") && has("No account configured") && has("Historical data required"), "market overview");
  check(!get(".md-scope") && !scope && !has("Check readiness"), "unexpected instrument form");
  tab(1);
  await waitFor(() => action("RECORD"), "source");
  check(!action("SUBSCRIBE") && !action("CHECK") && !calls.length, "manual connection controls");
  const input = get(".md-input input");
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, "btcusdt");
  input.dispatchEvent(new Event("input", { bubbles: true }));
  await tick();
  app.querySelectorAll("fieldset input")[1].click();
  await waitFor(() => get("fieldset select"), "depth control");
  get("fieldset select").value = "5";
  get("fieldset select").dispatchEvent(new Event("change", { bubbles: true }));
  await tick();
  const record = action("RECORD");
  record.click(); record.click();
  await waitFor(() => has("75123") && action("STOP_RECORD"), "receiving");
  for (const [phase, label] of [["GAP", "Data gap"], ["STALE", "Stale data"], ["RECONNECTING", "Reconnecting"], ["RECEIVING", "Receiving"]]) {
    state.phase = phase;
    await client.invalidateQueries({ queryKey: ["market-overview"] });
    await waitFor(() => has(label), phase);
  }
  tab(2);
  await waitFor(() => get(".md-recordings") && action("STOP_RECORD") && !action("STOP_RECORD").disabled, "capture controls");
  action("STOP_RECORD").click();
  await waitFor(() => has("test-session") && get(".md-coverage button"), "stored capture");
  get(".md-coverage button").click();
  await waitFor(() => has("Incomplete coverage") && has("Library instrument"), "capture link");
  check(scope.source_id === source_id && scope.instrument === instrument && scope.start_ns === start_ns && scope.end_ns === end_ns, "capture selection");
  tab(2);
  await waitFor(() => get("aside [data-receipt]"), "import list");
  get("aside [data-receipt]").click();
  await waitFor(() => has("No verified backtest interval") && get(".md-coverage button"), "import usability");
  await waitFor(() => get(".import-details .md-coverage button"), "import link visible");
  get(".import-details .md-coverage button").click();
  await waitFor(() => has("Incomplete coverage"), "import link");
  render("zh");
  await waitFor(() => has("区间覆盖不足") && has("未配置交易账户"), "bilingual limits");
  tab(1);
  await waitFor(() => action("RECORD") && !action("RECORD").disabled && has("未接收"), "return source");
  app.querySelectorAll("fieldset input")[1].click();
  await waitFor(() => get("fieldset select"), "return depth");
  get("fieldset select").value = "5";
  get("fieldset select").dispatchEvent(new Event("change", { bubbles: true }));
  await tick();
  lost = true;
  action("RECORD").click();
  await waitFor(() => has("未能确认操作结果"), "lost response");
  check(!has("private") && !bad.length && calls.join() === "RECORD,STOP_RECORD,RECORD",
    "duplicate or unexpected IPC " + JSON.stringify({ calls, bad }));
}
