// Exercise the read contract and real markup with an in-memory external simulation.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { createElement } = require("react");
const { renderToStaticMarkup } = require("react-dom/server");
const ts = require("typescript");

const experiment = "exp-" + "a".repeat(64);
const sha256 = "b".repeat(64);
const evidence = [{id:"notes.txt", sha256:"c".repeat(64)}, {id:"study.portfolio.json", sha256}];
const start_ns = "1700000000999999999", end_ns = "1700000001000000001";
const large = "9007199254740993.00000001";
const row = {
  opening:large, closing:large, covered_opening:large, covered_closing:large,
  net_flow:"0", net_gain:"0", return_pct:"0", fees:"0.00000001", internal_pairs:1, issues:[],
  native_opening:[{asset:"USD",amount:large}], native_closing:[{asset:"USD",amount:large}],
  native_fees:[{asset:"EUR", amount:"0.00000001"}],
};
const missing = {...row, closing:null, covered_closing:"18.28", net_gain:null, return_pct:null,
  native_closing:[{asset:"JPY",amount:"1000"}], issues:["MISSING_PRICE:JPY","UNMATCHED_TRANSFER"]};
const mark = {asset:"EUR", direction:"DIRECT", rate:"1.08", source:"archive", observed_ns:start_ns,
  available_ns:start_ns, max_age_ns:"20", cutoff_ns:end_ns};
const snapshot = {
  schema:"myrmeon-portfolio-returns/1", method:"MODIFIED_DIETZ", experiment_id:experiment,
  sha256, start_ns, end_ns, currency:"USD", portfolio:missing,
  accounts:[{...row, venue:"SIM", account:"first", return_pct:"2.05"}, {...missing, venue:"SIM", account:"second"}],
  venues:[{...missing, venue:"SIM"}], strategies:[{...missing, strategy:"A"}],
  books:[{...row, venue:"SIM", account:"first", strategy:"A", details:{
    quote:"USD", posted_realized:"4", unrealized_before_fees:"-1.79", pending:[{asset:"USD", amount:"-7"}], debt:[{asset:"USD", amount:"3"}],
    lots:[{asset:"ABC", quantity:"8", cost:"16", entry_fee:"0.01"},
          {asset:"DEF", quantity:"2", cost:"6", entry_fee:null}],
  }}],
  marks:[mark, {...mark, asset:"CAD", direction:"INVERSE", rate:"1.36"}],
};

let reply = snapshot, state;
const mocks = {
  "../../api": { experimentRequest: async (action, input) => {
    assert.equal(action, "read");
    assert.deepEqual(input, {experiment_id:experiment, portfolio:{evidence:1}});
    return reply;
  }},
  "../../refresh": {useAutoQuery:()=>({})},
  "@tanstack/react-query": {useQuery:()=>state},
  "./portfolio.css": {},
};
const source = readFileSync(join(__dirname, "../src/pages/research/PortfolioReturns.tsx"), "utf8");
const output = ts.transpileModule(source, {compilerOptions:{
  target:ts.ScriptTarget.ES2022, module:ts.ModuleKind.CommonJS, jsx:ts.JsxEmit.ReactJSX,
}}).outputText;
const ui = {};
new Function("require", "exports", output)(id => mocks[id] ?? require(id), ui);

async function check() {
  const read = () => ui.readPortfolio(experiment, evidence, 1);
  const render = zh => renderToStaticMarkup(createElement(ui.PortfolioReturns, {experiment, evidence, zh}));
  state = {isSuccess:true, data:await read()};
  const html = render(false);
  for (const value of [large + " USD", "0.00000001 EUR", "2.05%", "Missing price or FX rate · JPY",
    "Unmatched transfer", "Priced only 18.28", "1000 JPY", "1 EUR = 1.08 USD", "1 USD = 1.36 CAD",
    "Internal pairs", "-1.79 USD", "8 ABC · 16 USD · 0.01 USD", "2 DEF · 6 USD · —</div>", "-7 USD", "3 USD", ".999999999", ".000000001"]) {
    assert.ok(html.includes(value), value);
  }
  assert.doesNotMatch(html, /null%|NaN|0%/);
  assert.match(render(true), /缺少价格或汇率 · JPY/);
  state = {isError:true, error:new Error("STALE"), data:snapshot};
  assert.ok(!render(false).includes(large));
  assert.doesNotMatch(render(false), /File digest verified/);
  await assert.rejects(ui.readPortfolio(experiment, evidence, 0), /EVIDENCE_INVALID/);
  for (const changed of [{experiment_id:"other"}, {sha256:"c".repeat(64)}]) {
    reply = {...snapshot, ...changed};
    await assert.rejects(read(), /IDENTITY_MISMATCH/);
  }
  reply = {...snapshot, portfolio:{...row, opening:42}};
  await assert.rejects(read(), /RESPONSE_INVALID/);
  console.log("Portfolio read identity, precision, partial coverage and rendering passed");
}
check().catch(error => { console.error(error); process.exitCode = 1; });
