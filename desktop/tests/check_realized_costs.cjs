// Exercise the same fixed-point formatting used by the performance card.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const ts = require("typescript");

function load(name) {
  const source = readFileSync(join(__dirname, "../src/pages/lane", name + ".ts"), "utf8");
  const { outputText } = ts.transpileModule(source, { compilerOptions: {
    target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS
  }});
  const api = {};
  new Function("require", "exports", outputText)(load, api);
  return api;
}

const { realizedCosts } = load("recordAmounts");
const perp = {
  quote_asset: "USDT", fee_allocation: "WEIGHTED_AVERAGE_OPEN_POSITION",
  fees_paid: "7", pending_fees_by_asset: [{asset:"USDT", amount:"1"}],
  realized_fees: "0.25", realized_fees_by_asset: [{asset:"USDT", amount:"0.25"}],
  funding_cashflow: "-0.00000001"
};
assert.deepEqual(realizedCosts(perp), {fees:"0.25 USDT", native:null, funding:"-0.00000001 USDT"});
assert.equal(realizedCosts({...perp, funding_cashflow:"1.2"}).funding, "+1.2 USDT");
assert.equal(realizedCosts({...perp, funding_cashflow:null}).funding, "—");
assert.equal(realizedCosts({...perp, funding_cashflow:"0"}).funding, "0 USDT");
const spot = {
  quote_asset:"USDT", fee_allocation:"FIFO_DELIVERED_QUANTITY", funding_cashflow:"0",
  realized_fees:null, realized_fees_by_asset:[{asset:"BNB",amount:"0.02"},{asset:"USDT",amount:"1"}]
};
assert.deepEqual(realizedCosts(spot), {fees:"—", native:"0.02 BNB · 1 USDT", funding:null});
assert.equal(realizedCosts({...spot, realized_fees:"0"}).fees, "0 USDT");
assert.deepEqual(realizedCosts({...perp, quote_asset:null, realized_fees_by_asset:null}),
  {fees:"—", native:null, funding:"—"});
