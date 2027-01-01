import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { CapturePage } from "../src/pages/Capture";
import { currentPrices, readerObservation } from "../src/marketOverview";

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
  let scope, state, lost = false, accounts = [], reads = 0;
  const datasets = [], trash = [], managed = [];
  let hiddenReads = 0, losePurge = false;
  const prediction = { id: "adapter:polymarket", venue: "Polymarket", product: "PREDICTION", symbol: null };
  const question = "Synthetic outcome?";
  const instruments = ["No", "Yes"].map((outcome, i) =>
    ({ question, outcome, instrument: "pm." + String(i + 1).repeat(64) }));
  let other, maxDepth;
  const received = Date.now();
  const ns = ms => String(BigInt(ms) * 1_000_000n);
  const reader = { account: "alpha", session: 7, symbol: instrument, alias: "spot-quote", channel: "QUOTE",
    strategies: ["first"], gaps: 3, open_gaps: 1, delivery_ms: 17, reader_input_ns: ns(received),
    received_at_ns: ns(received), state: "RECENT", expires_at_ns: ns(received + 5000) };
  let readers = [reader, { ...reader, symbol: "ETHUSDT", strategies: [], received_at_ns: null, state: "UNKNOWN",
    expires_at_ns: null }, { ...reader, account: "beta", state: "STALE", received_at_ns: ns(received - 10000),
    expires_at_ns: null }];
  let live = op("NO_AUTHORIZATION", "CHECK_ACCESS", false);
  window.__TAURI_INTERNALS__ = { async invoke(method, { input } = {}) {
    if (method === "market_overview") {
      reads++;
      scope = input;
      const symbol = input?.instrument ?? null;
      return structuredClone({ schema: "market-overview/1", discovery_errors: [], local_error: null, accounts_error: null,
        markets: [{ ...item, symbol, kind: "adapter", sources: [source_id], accounts,
          operations: { OBSERVE: symbol ? op("NOT_SUBSCRIBED", "SUBSCRIBE") : op("SELECT_INSTRUMENT", "SELECT_INSTRUMENT"),
            PAPER: op("PAPER_PERMISSION_REQUIRED", "CHECK_ACCESS", false),
            BACKTEST: input?.start_ns ? op("COVERAGE_MISSING", "IMPORT_DATA") : op("SELECT_PERIOD", "SELECT_PERIOD"),
            LIVE: live } },
          { ...prediction, kind: "adapter", sources: [prediction.id], accounts: [],
            operations: { OBSERVE: op("SELECT_INSTRUMENT"), BACKTEST: op("SELECT_PERIOD"),
              PAPER: op("PAPER_PERMISSION_REQUIRED", "CHECK_ACCESS", false), LIVE: op("NO_AUTHORIZATION", "CHECK_ACCESS", false) } }],
        sources: [{ ...item, symbol, kind: "public", name: "binance-spot", provider: "Binance", transport: ["WS"],
          fields: ["TRADE", "DEPTH"], depths: [1, 5], max_depth: maxDepth, status: "NOT_SUBSCRIBED", as_of_ns: null,
          readers: accounts.length ? readers : [], subscribable: true, subscriptions: state ? [state] : [] },
          { ...prediction, kind: "public", name: "polymarket", provider: "Polymarket", transport: ["WS"],
            fields: ["QUOTE"], depths: [1], status: "NOT_SUBSCRIBED", as_of_ns: null, instruments,
            readers: [], subscribable: true, subscriptions: other ? [other] : [] }], datasets });
    }
    if (method === "capture_trash") {
      hiddenReads++;
      return { items: structuredClone(trash) };
    }
    if (method === "capture_manage") {
      managed.push(input.action);
      const list = input.action === "TRASH" ? datasets : trash;
      const index = list.findIndex(d => d.key === input.key && d.capture_id === input.capture_id);
      if (Object.keys(input).sort().join() !== "action,capture_id,key,revision" ||
          index < 0 || list[index].recording || !["TRASH", "RESTORE", "PURGE"].includes(input.action)) {
        bad.push(input);
        throw Error("private");
      }
      if (input.revision !== list[index].revision) throw {code: "CAPTURE_CHANGED", detail: "private"};
      const [row] = list.splice(index, 1);
      row.revision = managed.length.toString().repeat(64);
      if (input.action === "TRASH") trash.push(row);
      if (input.action === "RESTORE") datasets.push(row);
      if (input.action === "PURGE" && losePurge) throw { code: "CAPTURE_UNAVAILABLE", detail: "private" };
      return {ok: true};
    }
    if (method === "captures_list") return { captures: [], warnings: [] };
    if (method === "market_imports" && ["list", "fields"].includes(input.action))
      return { items: input.action === "list" ? [receipt] : [], next_offset: null };
    if (method !== "market_subscription") { bad.push(method); throw Error(method); }
    calls.push(input.action);
    const keys = "action,channels,consumer,depth," + (input.action === "STOP_RECORD" ? "expected_capture_id," : "") +
      "instrument,source_id";
    const pm = input.source_id === prediction.id;
    if (Object.keys(input).sort().join() !== keys || input.consumer !== "desktop" ||
        (pm ? input.instrument !== instruments[1].instrument || input.channels.join() !== "QUOTE" || input.depth !== 1
          : input.source_id !== source_id || input.instrument !== instrument ||
            input.channels.slice().sort().join() !== "DEPTH,TRADE" || input.depth !== (lost ? 5 : 7))) bad.push(input);
    if (lost) throw Error("private failure");
    if (input.action === "CHECK") return { ...input, phase: "CHECKED" };
    if (input.action === "RECORD") {
      const next = { ...input, channels: input.channels.slice().sort(), attached: pm ? ["reader-1"] : ["reader-1", "desktop"], paused: [], phase: "RECEIVING",
        events: 2, gaps: 0, reconnects: 0, recording: true, recorded_events: 2, recorded_bytes: 64, limit_bytes: 4096,
        capture_id: (pm ? "b" : "a").repeat(32), recorded_first_ns: ns(Date.now() - 250), recorded_last_ns: ns(Date.now()),
        last_received_at_ns: ns(Date.now()), latest: { channel: "TRADE", payload: { price: "75123", qty: "0.5" } } };
      if (pm) other = next;
      else state = next;
      return structuredClone(next);
    }
    if (input.action === "STOP") {
      if (pm || state.recording) bad.push(input);
      state.attached = state.attached.filter(consumer => consumer !== "desktop");
    }
    if (input.action === "STOP_RECORD") {
      if (pm || input.expected_capture_id !== state.capture_id) { bad.push(input); throw { code: "CAPTURE_CHANGED" }; }
      state.recording = false;
      datasets.push({ kind: "capture", key: "d".repeat(64), revision: "e".repeat(64), capture_id: state.capture_id, source_id, instrument, start_ns, end_ns, recording: false,
        channels: input.channels, depth: input.depth, events: 2, gaps: 1, integrity: "UNKNOWN", usable: false });
    }
    return structuredClone(state);
  } };
  const choose = async name => {
    const button = [...app.querySelectorAll(".md-venue")].find(el => el.textContent.includes(name));
    button.click();
    await waitFor(() => get(".md-selection")?.textContent.includes(name), "open " + name);
  };
  async function typeSymbol(symbol, selector = ".recording-form > input") {
    const input = get(selector);
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, symbol);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await tick();
  }
  async function selectBook() {
    app.querySelectorAll(".recording-fields input")[1].click();
    await waitFor(() => get(".recording-pick button"), "depth control");
    get(".recording-pick button:last-child").click();
    await tick();
  }
  render("en");
  await waitFor(() => get(".md-venue") && has("Add account"), "market overview");
  check(!get(".recording-form") && !scope && !has("Check readiness"), "unexpected instrument form");
  await choose("Binance");
  check(has("Recording supported") && has("No account configured") && has("Historical data required"), "initial diagnostics");
  accounts = ["alpha", "beta", "gamma", "offline"].map(name => ({
    name, read_status: "MATCHED", configured: true, scoped: false, service_status: "available",
    trading_authorized: false, ready: false, reason: null, send_control: null, reader_offline: name === "offline",
  }));
  await client.invalidateQueries({ queryKey: ["market-overview"] });

  await waitFor(() => action("RECORD") && has("gamma") && has("Freshness unknown") && has("Reader offline"), "source");
  check(!action("SUBSCRIBE") && action("CHECK").disabled && !calls.length, "manual connection controls");
  const observations = app.querySelectorAll(".md-observation");
  const channels = app.querySelectorAll(".md-binding");
  check(observations.length === 2 && channels.length === 3 && observations[0].textContent.includes("alpha")
    && observations[1].textContent.includes("beta") && channels[0].textContent.includes("Recently received")
    && channels[1].textContent.includes("ETHUSDT") && channels[1].textContent.includes("Receipt time unknown")
    && !channels[1].textContent.includes("first") && channels[2].textContent.includes("Stale"), "reader scope");
  const before = reads;
  await new Promise(resolve => setTimeout(resolve, 5000));
  await waitFor(() => channels[0].textContent.includes("Stale"), "local snapshot expiry");
  check(!calls.length && reads === before && channels[1].textContent.includes("Receipt time unknown"), "expiry must not poll or infer");
  accounts = [];
  await typeSymbol("BTC/USDT");
  check(action("RECORD").disabled && action("CHECK").disabled, "invalid symbol");
  await typeSymbol("btcusdt");
  await selectBook();
  const custom = ".recording-depth input";
  check(!get(custom) && !action("RECORD").disabled, "legacy presets only");
  maxDepth = 20;
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => get(custom)?.value === "5" && has("Max 20 levels"), "published depth limit");
  for (const invalid of ["", "0", "-1", "2.5", "21", "1e1"]) {
    await typeSymbol(invalid, custom);
    check(action("RECORD").disabled && action("CHECK").disabled && get(custom).getAttribute("aria-invalid") === "true",
      "invalid custom depth " + invalid);
  }
  for (const valid of ["1", "20", "7"]) {
    await typeSymbol(valid, custom);
    check(!action("RECORD").disabled && !action("CHECK").disabled, "valid custom depth " + valid);
  }
  check(!get('.recording-pick [aria-pressed="true"]'), "custom choice did not clear preset");
  action("CHECK").click();
  await waitFor(() => has("Connection checked") && !action("CHECK").disabled, "check only");
  check(!state && !action("STOP_RECORD") && calls.join() === "CHECK", "check changed recording");
  const record = action("RECORD");
  record.click(); record.click();
  await waitFor(() => has("75123") && action("STOP_RECORD") && get(".recording-form button.primary:enabled"), "receiving");
  check(has("7 levels") && !action("RECORD") && has("Locate recording"), "duplicate settings should locate");
  get(".recording-form button.primary").click();
  await waitFor(() => document.activeElement === get(".recording-row"), "duplicate focus");
  check(calls.join() === "CHECK,RECORD", "duplicate start");
  for (const [phase, label] of [["GAP", "Data gap"], ["STALE", "Stale data"], ["RECONNECTING", "Reconnecting"], ["RECEIVING", "Receiving"]]) {
    state.phase = phase;
    await client.invalidateQueries({ queryKey: ["market-overview"] });
    await waitFor(() => get(".recording-health")?.textContent.includes(label), phase);
  }
  state.recorded_last_ns = ns(Date.now() - 12000);
  state.last_received_at_ns = ns(Date.now());
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => get(".recording-health .recording-warning")?.textContent.includes("Stale data")
    && get(".recording-health")?.textContent.includes("s ago"), "observer cannot renew recording freshness");
  await choose("Polymarket");
  check(!get(custom), "custom depth on source without order book");
  const picker = get(".recording-form select");
  picker.value = question;
  picker.dispatchEvent(new Event("change", { bubbles: true }));
  await tick();
  check(action("RECORD").disabled && action("CHECK").disabled, "implicit outcome");
  get(".recording-label button").click();
  await tick();
  await typeSymbol("pm." + "3".repeat(64));
  check(action("RECORD").disabled, "unverified outcome ID");
  await typeSymbol(instruments[1].instrument);
  check(!action("RECORD").disabled && has("Yes"), "verified ID");
  get(".recording-label button").click();
  await tick();
  get(".recording-form select").value = question;
  get(".recording-form select").dispatchEvent(new Event("change", { bubbles: true }));
  await tick();
  get(".recording-pick button:last-child").click();
  await tick();
  action("RECORD").click();
  await waitFor(() => app.querySelectorAll(".recording-row").length === 2 && has(question + " · Yes"), "two tasks");
  get("#md-panel-title + button").click();
  await tick();
  tab(1);
  await waitFor(() => get(".data-library") && action("STOP_RECORD") && !action("STOP_RECORD").disabled, "capture controls");
  get(".capture-count").click();
  check(document.activeElement === get("#active-recordings"), "recording count navigation");
  action("STOP_RECORD").click();
  await waitFor(() => get(".recording-dialog[open]"), "stop confirmation");
  state.capture_id = "c".repeat(32);
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => action("CONFIRM_STOP_RECORD")?.disabled && has("Recording changed"), "stale stop guard");
  check(calls.join() === "CHECK,RECORD,RECORD", "stale stop was sent");
  get(".recording-dialog button").click();
  await tick();
  action("STOP_RECORD").click();
  await waitFor(() => get(".recording-dialog[open]") && !action("CONFIRM_STOP_RECORD").disabled, "replacement stop");
  action("CONFIRM_STOP_RECORD").click();
  await waitFor(() => has("Save unconfirmed") && get("[data-reuse]") === null, "unverified archive");
  check(other.recording && state.attached.join() === "reader-1,desktop" && app.querySelectorAll(".recording-row").length === 1,
    "unrelated recording or reader detached");
  datasets[0].integrity = "VERIFIED";
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => get(".recording-receipt")?.textContent.includes("Saved") && get("[data-reuse]"), "stored capture");
  action("STOP").closest("details").open = true;
  action("STOP").click();
  await waitFor(() => !action("STOP") && state.attached.join() === "reader-1", "independent observation stop");
  check(other.recording && !state.recording && !bad.length, "observation stop affected a recording");
  maxDepth = null;
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => !get("[data-reuse]"), "custom depth requires current feed support");
  maxDepth = 20;
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => get("[data-reuse]"), "custom depth available again");
  get("[data-reuse]").click();
  await waitFor(() => action("RECORD") && !action("RECORD").disabled, "reuse capture");
  check(get(".recording-form > input").value === instrument && get(custom).value === "7"
    && calls.join() === "CHECK,RECORD,RECORD,STOP_RECORD,STOP", "settings reused without starting");
  get("#md-panel-title + button").click();
  await tick();
  tab(1);
  await waitFor(() => get('[data-kind="capture"] .library-instrument'), "capture entry");
  get('[data-kind="capture"] .library-instrument').click();
  await waitFor(() => get("[data-locate]"), "capture details");
  get("[data-locate]").click();
  await waitFor(() => has("Incomplete coverage") && has("Library instrument"), "capture link");
  check(scope.source_id === source_id && scope.instrument === instrument && scope.start_ns === start_ns && scope.end_ns === end_ns, "capture selection");
  // A cached LIVE assessment must lose its green state even when the active
  // tab never opens Reader details. Other channels cannot renew this price.
  accounts = ["alpha", "beta"].map(name => ({
    name, read_status: "MATCHED", configured: true, scoped: false, service_status: "available",
    trading_authorized: true, ready: true, reason: null, send_control: "AUTHORIZED", reader_offline: false,
    recent_price: true,
  }));
  live = { ...op("READY", "NONE"), ready: true };
  const start = Date.now();
  const quote = (account, age, channel) => ({ ...reader, account, channel,
    received_at_ns: ns(start - age), expires_at_ns: ns(start - age + 5000) });
  readers = [quote("alpha", 2600, "BOOK_DELTA"), quote("alpha", 2800, "QUOTE"),
    quote("beta", 4100, "BOOK_SNAPSHOT"), quote("beta", 0, "TRADE"),
    { ...quote("beta", 0, "QUOTE"), symbol: "ETHUSDT" }, quote("other", 0, "QUOTE")];
  const coverage = text => get('.md-list [data-operation="LIVE"] [data-flag="true"]')
    && get(".md-matrix tbody tr:last-child td:last-child")?.textContent.includes(text);
  const accountState = index => app.querySelectorAll(".md-account .md-status")[index];
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => coverage("Recent quotes · 2/2"), "both accounts covered");
  const snapshot = client.getQueryData(["market-overview", scope]);
  const feeds = new Map(snapshot.sources.map(feed => [feed.id, feed]));
  const liveAt = ms => currentPrices(snapshot.markets[0], feeds, start + ms).operations.LIVE;
  check(readerObservation(readers[2], start + 899).state === "RECENT" && liveAt(899).ready === true
    && readerObservation(readers[2], start + 900).state === "STALE" && liveAt(900).ready === null
    && liveAt(2400).ready === false && snapshot.markets[0].operations.LIVE.ready === true, "expiry boundaries and immutable cache");
  const expiryReads = reads;
  await waitFor(() => coverage("Recent quotes · 1/2"), "one account expired");
  check(accountState(0).dataset.tone === "ready" && accountState(1).textContent === "No recent quote"
    && accountState(1).dataset.tone !== "ready", "independent quote coverage");
  render("zh");
  await waitFor(() => coverage("近期报价 · 1/2") && accountState(1).textContent === "暂无近期报价", "Chinese coverage");
  await waitFor(() => coverage("暂无近期报价") && accountState(0).textContent === "暂无近期报价", "all expired");
  check(reads === expiryReads && !has("新单逐笔核验") && !get('.md-account [data-tone="ready"]'),
    "expiry must not requery or leave stale green accounts");
  render("en");
  accounts[0] = { ...accounts[0], ready: false, trading_authorized: false, send_control: null };
  live = { ...op("MIXED", "CHECK_ACCOUNT"), ready: null, authorized: null };
  readers = [quote("alpha", 0, "QUOTE")];
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => coverage("Recent quotes · 1/2") && accountState(0).textContent === "No local grant"
    && accountState(1).textContent === "No recent quote", "cannot combine grant and price");
  check(!get('.md-account [data-tone="ready"]'), "quote became an authorization");
  accounts = [];
  live = op("NO_AUTHORIZATION", "CHECK_ACCESS", false);
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  get("#md-panel-title + button").click();
  await tick();
  tab(1);
  await waitFor(() => get("[data-receipt] .library-instrument"), "import list");
  get("[data-receipt] .library-instrument").click();
  await waitFor(() => has("No verified backtest interval") && get("[data-locate]"), "import usability");
  get("[data-locate]").click();
  await waitFor(() => has("Incomplete coverage"), "import link");
  render("zh");
  await waitFor(() => has("区间覆盖不足") && has("未配置交易账户"), "bilingual limits");
  await waitFor(() => action("RECORD") && !action("RECORD").disabled && has("未接收"), "return source");
  await selectBook();
  check(get(custom).value === "5" && has("上限 20 档") && has("自填档位"), "Chinese preset and depth limit");
  lost = true;
  action("RECORD").click();
  await waitFor(() => has("未能确认操作结果"), "lost response");
  check(!has("private") && !bad.length && calls.join() === "CHECK,RECORD,RECORD,STOP_RECORD,STOP,RECORD",
    "duplicate or unexpected IPC " + JSON.stringify({ calls, bad }));
  // Only an explicit action on an exact closed public recording can change its files.
  check(hiddenReads === 0 && managed.length === 0, "eager trash reads or writes");
  get("#md-panel-title + button").click();
  await tick();
  tab(1);
  await waitFor(() => get(".data-library"), "library management");
  const filterSource = async origin => {
    const select = get(".library-filters select:last-of-type");
    await waitFor(() => !select.disabled, "management settled");
    select.value = origin;
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await tick();
  };
  const captureRow = () => get('[data-kind="capture"] .library-instrument');
  const change = name => get('[data-capture-action="' + name + '"]');
  const confirm = name => get('[data-capture-confirm="' + name + '"]');
  async function review(name) {
    await waitFor(captureRow, "capture row for " + name);
    if (!get(".library-details")) captureRow().click();
    await waitFor(() => change(name) && !change(name).disabled, "choose " + name);
    change(name).click();
    await waitFor(() => confirm(name) && get(".import-confirm")?.textContent.includes(state.capture_id), "confirm " + name);
  }
  await filterSource("capture");
  await waitFor(captureRow, "capture row");
  if (!get(".library-details")) captureRow().click();
  await waitFor(() => change("TRASH"), "closed capture");
  datasets[0].recording = true;
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => !change("TRASH"), "active capture cannot be moved");
  datasets[0].recording = false;
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await review("TRASH");
  check(has("不会释放磁盘空间") && !change("PURGE") && !managed.length, "trash warning and confirmation");
  get(".import-confirm button").click();
  await tick();
  check(!managed.length && !confirm("TRASH"), "cancel moved capture");
  await review("TRASH");
  datasets[0].revision = "f".repeat(64);
  await client.invalidateQueries({ queryKey: ["market-overview"] });
  await waitFor(() => !confirm("TRASH") && change("TRASH"), "confirmation followed new revision");
  await review("TRASH");
  datasets[0].revision = "a".repeat(64);
  confirm("TRASH").click();
  await waitFor(() => has("录制记录已变更") && !get(".library-details"), "stale capture response");
  check(!trash.length && managed.join() === "TRASH" && !has("private"), "stale request was repeated");
  await review("TRASH");
  const move = confirm("TRASH");
  move.click(); move.click();
  await waitFor(() => !captureRow() && has("文件仍占用磁盘空间"), "moved into trash");
  await filterSource("trash");
  await review("RESTORE");
  check(!get("[data-reuse]") && !get("[data-locate]") && !has("复制数据引用"), "trashed capture offered for reuse");
  confirm("RESTORE").click();
  await waitFor(() => has("录制已恢复到资料库") && !captureRow(), "restored capture");
  render("en");
  await filterSource("capture");
  await review("TRASH");
  confirm("TRASH").click();
  await waitFor(() => !captureRow() && has("Files still use disk space"), "second trash");
  await filterSource("trash");
  await review("PURGE");
  check(has("This cannot be undone") && has("free disk space"), "permanent deletion warning");
  losePurge = true;
  const purge = confirm("PURGE");
  purge.click(); purge.click();
  await waitFor(() => has("Outcome unconfirmed") && !captureRow(), "ambiguous purge reread");
  check(!datasets.length && !trash.length && !bad.length && !has("private") &&
    managed.join() === "TRASH,TRASH,RESTORE,TRASH,PURGE" && other.recording && state.attached.join() === "reader-1",
    "wrong capture management target or duplicate request " + managed.join());
}
