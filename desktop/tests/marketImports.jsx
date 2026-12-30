import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { CapturePage } from "../src/pages/Capture";

export async function testImports({ root, app, waitFor, check, tick }) {
  const client = new QueryClient({defaultOptions:{queries:{retry:false}}});
  const render = language => root.render(<QueryClientProvider client={client}>
    <CapturePage language={language} />
  </QueryClientProvider>);
  const records = Array.from({length: 14}, (_, i) => ({
    receipt_sha256: (i + 1).toString(16).repeat(64), raw_sha256: "a".repeat(64),
    revision: 1, trashed: false, status: i === 1 ? "REJECTED" : "NORMALIZED",
    format: "csv", symbol: "BTC", venue: "West", source: "depth", provider: "Vendor", listing: "BTC-1",
    rows: 3, field_count: 13, mapped_count: i === 1 ? 0 : 1, bytes: 532,
    first_ns: "1741302100123456789", last_ns: "1741302100987654321",
  }));
  const get = selector => app.querySelector(selector);
  const button = (name, area = app) => [...area.querySelectorAll("button")].find(b => b.textContent === name);
  const row = i => get('aside [data-receipt="' + records[i].receipt_sha256 + '"]');
  const count = () => app.querySelectorAll("aside [data-receipt]").length;
  const has = text => app.textContent.includes(text);
  const actions = [], bad = [];
  let fault, captures = 0, reads = 0;
  const observed = {supported:true, configured:null, authorized:null, ready:null, reason:"UNVERIFIED"};
  const absent = {supported:false, configured:false, authorized:false, ready:false, reason:"NOT_SUPPORTED"};
  const account = {name:"alpha", service_status:"available", trading_authorized:true, read_status:"MATCHED",
    send_control:"AUTHORIZED", reason:null, configured:true, ready:true, scoped:false};
  const direct = { id:"exchange", venue:"Binance", product:"SPOT", kind:"adapter", symbol:null, sources:["book"],
    accounts:[account, {...account, name:"beta", service_status:"needs_review", ready:false, trading_authorized:false,
      reason:"VENUE_RECONCILIATION_INCOMPLETE", send_control:"PARENT_STOP"}],
    operations:{OBSERVE:observed, BACKTEST:observed, PAPER:observed, LIVE:{...observed, reason:"MIXED"}} };
  const ref = { id:"ref", venue:"Bybit", product:"PERP", kind:"reference", symbol:null, sources:["ref"], accounts:[],
    operations:{OBSERVE:{...observed, reason:"REFERENCE_ONLY"}, BACKTEST:absent, PAPER:absent, LIVE:absent} };
  const feed = { id:"book", venue:"Binance", product:"SPOT", kind:"public", symbol:null, fields:["QUOTE"],
    transport:["WS"], provider:"Binance", name:"main", status:"UNVERIFIED", as_of_ns:null };
  const directory = {schema:"market-overview/1", discovery_errors:[], local_error:null, accounts_error:null,
    markets:[direct,ref], sources:[feed,{...feed,id:"ref",kind:"reference",venue:"Bybit",provider:"Bybit",name:"ref",product:"PERP"}]};

  const page = (items, {offset, limit}) => ({ items: structuredClone(items.slice(offset, offset + limit)),
    next_offset: items.length > offset + limit ? offset + limit : null });
  window.__TAURI_INTERNALS__ = { async invoke(method, args) {
    if (method === "market_overview") {
      reads++;
      if (Object.keys(args ?? {}).length) bad.push("directory arguments");
      return structuredClone(directory);
    }
    if (method === "captures_list") { captures++; return { captures: [], warnings: [] }; }
    if (method !== "market_imports" || Object.keys(args).join() !== "input") {
      bad.push(method); throw Error(method);
    }
    const input = args.input;
    actions.push(input);
    const { action, receipt_sha256, expected_revision, query, trashed } = input;
    const keys = Object.keys(input).sort().join();
    if (action === "list") {
      if (keys !== "action,limit,offset,query,trashed") bad.push(keys);
      return page(records.filter(r => r.trashed === trashed && r.symbol.includes(query)), input);
    }
    const record = records.find(r => r.receipt_sha256 === receipt_sha256);
    if (action === "fields") {
      if (keys !== "action,limit,offset,receipt_sha256") bad.push(keys);
      return page(Array.from({length: 13}, (_, i) => ({
        field: "/column-" + i, target: i ? null : "ask_price", usage: record.status === "REJECTED"
          ? "UNVERIFIED" : i ? "RETAINED_ONLY" : "MAPPED", present: 2, missing: 1, null: 1, empty: 0,
      })), input);
    }
    if (!["trash", "restore"].includes(action) || keys !== "action,expected_revision,receipt_sha256") {
      bad.push(keys); throw Error();
    }
    if (record.revision !== expected_revision || record.trashed === (action === "trash")) {
      throw {code: "IMPORT_CHANGED", detail: "private"};
    }
    record.revision++;
    record.trashed = !record.trashed;
    if (fault === "lost") throw {code: "IMPORTS_UNAVAILABLE", detail: "private"};
    if (fault === "wrong") return { ...record, raw_sha256: "9".repeat(64) };
    return structuredClone(record);
  } };
  const changes = () => actions.filter(a => ["trash", "restore"].includes(a.action));
  render("en");
  await waitFor(() => has("Varies") && has("alpha") && has("beta"), "market default");
  check(!captures && !actions.length && reads === 1 && has("New orders stopped"), "background trading or capture reads");
  check(get(".md-matrix tbody").rows.length === 4 && get(".md-account .md-status").dataset.tone === "ready",
    "account capabilities");
  get(".md-list tbody tr:last-child button").click();
  await waitFor(() => has("Bybit") && !get(".md-account"), "reference only");
  check(!has("alpha") && get(".md-matrix tbody tr:last-child td").dataset.flag === "false", "reference inherited access");
  get(".md-related").click();
  await waitFor(() => has("WebSocket") && has("Linked markets") && has("Not checked"), "linked source");
  check(get(".md-list tbody tr:last-child button").getAttribute("aria-pressed") === "true", "selected source");
  get(".md-related").click();
  await waitFor(() => has("Varies") && !get(".md-account"), "return market");
  render("zh");
  await waitFor(() => has("市场总览") && has("仅参考"), "translated overview");
  check(reads === 1 && !captures, "extra requests");
  directory.markets[1].operations.LIVE = { ...observed, configured:true, authorized:true, ready:true, reason:"READY" };
  await client.invalidateQueries({queryKey:["market-overview"]});
  await waitFor(() => has("市场列表读取失败") && !get(".md-list"), "reference accepted live access or stale rows retained");
  render("en");
  await waitFor(() => button("Data library"), "library tab");
  button("Data library").click();
  await waitFor(() => count() === 12 && captures === 1, "combined library");
  button("Imports").click();
  await waitFor(() => count() === 12, "imports list");
  check(!get(".import-details") && actions.length === 1, "implicit import selection");
  button("Next").click();
  await waitFor(() => count() === 2 && row(13), "second page");
  button("Previous").click();
  await waitFor(() => row(0), "first page");
  row(0).click();
  await waitFor(() => has("/column-11") && has("ask_price"), "mapped fields");
  get(".import-details summary").click();
  check(has("1741302100123456789 ns") && has(records[0].raw_sha256), "exact import details");
  button("Next", get(".import-details")).click();
  await waitFor(() => has("/column-12") && !has("ask_price"), "field page");
  button("Move to trash").click();
  await waitFor(() => button("Cancel"), "confirm");
  button("Cancel").click();
  await tick();
  check(!changes().length, "cancel wrote");
  button("Move to trash").click();
  await waitFor(() => button("Cancel"), "confirm again");
  row(1).click();
  await waitFor(() => has("Unverified") && !get(".import-confirm"), "confirmation followed selection");
  app.style.width = "340px";
  const panel = get(".market-imports");
  check(panel.scrollWidth <= panel.clientWidth, "import overflow");
  app.style.width = "";
  button("Move to trash").click();
  await waitFor(() => button("Cancel"), "revision confirm");
  records[1].revision++;
  button("Move to trash").click();
  await waitFor(() => has("This import changed") && row(1) && !get(".import-details"), "changed revision");
  check(!has("private") && changes().length === 1 && !records[1].trashed, "stale replay");
  row(1).click();
  await waitFor(() => has("Unverified"), "reselect");
  button("Move to trash").click();
  await waitFor(() => button("Cancel"), "confirm trash");
  const submit = button("Move to trash");
  submit.click(); submit.click();
  await waitFor(() => has("Moved to trash.") && !row(1) && row(0), "record moved");
  check(changes().length === 2 && changes()[1].expected_revision === 2, "duplicate trash or old revision");
  button("Trash").click();
  await waitFor(() => row(1) && count() === 1, "trash list");
  row(1).click();
  await waitFor(() => button("Restore"), "restore");
  render("zh");
  await waitFor(() => button("恢复") && has("未核验"), "translated restore");
  button("恢复").click();
  await waitFor(() => button("取消"), "restore confirm");
  check(changes().length === 2, "restore without confirmation");
  fault = "lost";
  button("恢复").click();
  await waitFor(() => has("未能确认") && has("回收站为空"), "lost response");
  check(changes().length === 3 && changes()[2].expected_revision === 3, "restore replay");
  button("资料库").click();
  await waitFor(() => row(1), "library reread");
  row(1).click();
  await waitFor(() => button("移到回收站"), "wrong response");
  button("移到回收站").click();
  await waitFor(() => button("取消"), "confirm wrong");
  fault = "wrong";
  button("移到回收站").click();
  await waitFor(() => has("未能确认") && !row(1) && row(0), "wrong receipt accepted");
  check(!bad.length && !has("private") && changes().length === 4 && captures === 1, "unexpected imports IPC");
}
