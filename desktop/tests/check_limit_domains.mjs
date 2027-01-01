// Pure form and display functions only. No renderer, webview or IPC process.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

const read = name => readFileSync(new URL(name, import.meta.url), "utf8");
const cases = JSON.parse(read("../../tests/limit_boundaries.json"));
function logic(component) {
  const { outputText, diagnostics } = ts.transpileModule(read("../src/pages/lane/" + component + ".tsx"), {
    fileName: component + ".tsx", reportDiagnostics: true,
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX },
  });
  assert.deepEqual(diagnostics, []);
  const exports = {};
  // The exported functions exercised here have no runtime imports.
  Function("require", "exports", "FormData", outputText)(() => ({}), exports, class {
    constructor(values) { return new Map(Object.entries(values)); }
  });
  return exports;
}

const { orderDraft, inheritedDraft, extract, matchesFundingMode } = logic("StrategyWorkspace");
const shared = {account_funded:true, desk_activation:true, initial_funding:true};
const ordinary = extract(JSON.stringify({kind:"CONTINUOUS",strategy:{manifest:{strategy_id:"A"}}}));
const explicit = {...ordinary, initial_allocation:"15"};
const holdings = {...ordinary, position_transfer:{sources:[{source:"book-a",quantity:"1"}]}};
for (const initial_funding of [true,false]) {
  const review = {...shared, initial_funding};
  assert.equal(matchesFundingMode(review,ordinary),true);
  for (const wrong of [explicit,holdings,{...ordinary,execution:{product:"PERP"}},{kind:"SINGLE_EXECUTION"}])
    assert.equal(matchesFundingMode(review,wrong),false);
  assert.equal(matchesFundingMode({...review,desk_activation:false},ordinary),false);
}
const addition = {account_funded:true, desk_activation:true, adds_strategy:true};
assert.equal(matchesFundingMode(addition,ordinary),true);
for (const wrong of [explicit,holdings,{...ordinary,execution:{product:"PERP"}},{kind:"SINGLE_EXECUTION"}])
  assert.equal(matchesFundingMode(addition,wrong),false);
for (const changed of [{initial_funding:true},{funding_pending:true},{account_funded:false},{desk_activation:false}])
  assert.equal(matchesFundingMode({...addition,...changed},ordinary),false);
const transfer = {desk_activation:true, initial_funding:true};
assert.equal(matchesFundingMode(transfer,ordinary),false);
assert.equal(matchesFundingMode(transfer,explicit),true);
assert.equal(matchesFundingMode(transfer,holdings),true);
assert.equal(matchesFundingMode({desk_activation:true},ordinary),true);
console.log("PASS account-funded activation, existing books and explicit transfer review boundaries");
const { displayLimit } = logic("ManualLive");
const { fundingInput } = logic("FundingForm");
const en = (_, text) => text;
const max = "999999999999999999.99999999";
const base = { product: "SPOT", base: "ETH", quote: "USDT", quantity: "1", price: "10", tif: "GTC",
  capital: max, max_order: max, max_position_notional: max, fee_upper_bps: "10", side: "BUY" };
const draft = (values, bound = true) => orderDraft({ ...base, ...values }, "fixture", false, bound);

const opening = { ...base, min_order_notional: "1", max_open_orders: "2", max_in_flight_notional: "9", price_band_bps: "0" };
assert.throws(() => draft(opening)); // Reject conflicting inputs outside the UI transition.
assert.deepEqual(inheritedDraft(opening), { product:"SPOT", base:"ETH", quote:"USDT",
  quantity:"1", price:"10", tif:"GTC", side:"BUY", fee_upper_bps:"10" });
for (const [side, key] of [["BUY", "payment_cap"], ["SELL", "market_cap"]]) {
  const ticket = { ...opening, tif:"MARKET", side, max_order:"42", payment_cap:"17" };
  const bound = inheritedDraft(ticket);
  assert.equal(bound[key], side === "BUY" ? "17" : "42");
  assert.equal(orderDraft(bound, "t", false, true).limits.max_order, orderDraft(ticket, "t", false, false).limits.max_order);
}
assert.equal(inheritedDraft({ ...opening, product:"PERP", tif:"MARKET", max_order:"37" }).market_cap, "37");
assert.equal(opening.price_band_bps, "0");
console.log("PASS opening-only limits removed, explicit market caps preserved, inherited validation unchanged");

for (const side of ["BUY", "SELL"]) {
  assert.deepEqual(draft({ side }).limits, { inherit_account_limits: true, fee_upper_bps: 10 });
  assert.equal(JSON.stringify(draft({ side })).includes(max), false);
  const market = { side, tif: "MARKET" };
  const cap = side === "BUY" ? "payment_cap" : "market_cap";
  for (const value of [undefined, max, "0", "-1", "0.000000001"])
    assert.throws(() => draft({ ...market, [cap]: value }));
  assert.equal(draft({ ...market, [cap]: "12.00000001" }).limits.max_order, "12.00000001");
  const perp = { ...market, product: "PERP", initial_margin_bps: "1000", maintenance_margin_bps: "500" };
  assert.throws(() => draft(perp));
  assert.equal(draft({ ...perp, market_cap: "15" }).limits.max_order, "15");
}
for (const [field, values] of [["max_open_orders", cases.counts], ["price_band_bps", cases.bands]]) {
  assert.equal(draft({ [field]: "  " }, false).limits.ticket_settings, undefined);
  for (const value of values.valid) {
    const order = draft({ [field]: String(value) }, false);
    assert.equal(order.limits.ticket_settings[field], value);
    assert.deepEqual(extract(JSON.stringify(order)), order);
  }
  for (const value of values.invalid) {
    const invalid = typeof value === "boolean" ? value : String(value);
    assert.throws(() => draft({ [field]: invalid }, false));
    const order = draft({}, false);
    order.limits.ticket_settings = { [field]: value };
    assert.throws(() => extract(JSON.stringify(order)));
  }
}
const finite = (key, value, source) => displayLimit(key, value, source, { value, source, state: "FINITE" }, en);
for (const source of ["DEFAULT", "EXPLICIT", "UNKNOWN"]) {
  for (const value of [0, 2, "9007199254740993", "9223372036854775807"])
    assert.equal(finite("max_open_orders", value, source), String(value));
  assert.equal(finite("max_position_notional", max, source), max);
}
const disabled = { value: Number.MAX_SAFE_INTEGER, state: "DISABLED", source: "DEFAULT" };
assert.equal(displayLimit("max_open_orders", disabled.value, "DEFAULT", disabled, en), "No extra limit");
assert.equal(displayLimit("max_open_orders", 2, "DEFAULT", { ...disabled, value: 2 }, en), "2");
assert.equal(displayLimit("max_open_orders", disabled.value, "EXPLICIT", disabled, en), String(disabled.value));
assert.equal(displayLimit("max_open_orders", 2 ** 53, "DEFAULT", disabled, en), "Unknown");
assert.equal(displayLimit("max_position_notional", max, "EXPLICIT",
  { ...disabled, source: "EXPLICIT", value: max }, en), max);
assert.equal(displayLimit("max_position_notional", "0", "EXPLICIT",
  { ...disabled, source: "EXPLICIT", value: "0" }, en), "Off");
assert.equal(displayLimit("price_band_bps", null, null, undefined, en), "Unknown");
const funding = value => fundingInput({ strategy: "one", amount: "500", days: "1", max_cumulative_notional: value },
  { action: "authorize", view: { books: [] }, t: en });
assert.ok(!("max_cumulative_notional" in funding("")));
for (const value of cases.turnover.valid) assert.equal(funding(value).max_cumulative_notional, value);
for (const value of cases.turnover.invalid) assert.throws(() => funding(value));
console.log("PASS draft, JSON import, account display, market budgets, count, bps, turnover");
