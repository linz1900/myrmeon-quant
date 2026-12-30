// Existing bridge replies and in-memory variants. No Tauri, database or live account.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const built = esbuild.buildSync({
  stdin: { contents: 'export * from "./contractEconomics"; export * from "./contractPage";',
    resolveDir: fileURLToPath(new URL("../src/pages/lane/", import.meta.url)) },
  write: false, bundle: true, format: "esm", platform: "node",
});
const { contractPage, contractFillFees, selectedSettlement, unresolvedOrders, perpetualHistoryTargets, AdvancedJournal, coversService } =
  await import("data:text/javascript;base64," + Buffer.from(built.outputFiles[0].contents).toString("base64"));
const bytes = readFileSync(process.argv[2]);
assert.equal(createHash("sha256").update(bytes).digest("hex"), process.argv[3]);
const rows = JSON.parse(bytes);
assert.deepEqual(rows.map(c => c.owner.contract_id), ["original", "successor"]);
function target(c) {
  const owner = c.owner, order = c.pages.orders.data[0];
  return { account:c.account, lane:c.lane, order:order.id, instrument:order.instrument, strategy:owner.strategy_id,
    allocation:owner.allocation_id, contract:owner.contract_id, generation:owner.generation,
    grant:owner.grant_id, grantGeneration:owner.grant_generation };
}
const signal = new AbortController().signal;
const never = () => assert.fail("Unexpected page read");
for (const c of rows) {
  const t = target(c);
  const orders = contractPage(c.pages.orders, t, c.id, {section:"orders",offset:0});
  const fills = contractPage(c.pages.fills, t, c.id, {section:"fills",offset:0,anchor:orders.anchor});
  assert.equal(unresolvedOrders(orders), 0);
  assert.deepEqual(await contractFillFees(fills,t,c.id,never,signal), [{asset:"USDT",amount:"0"}]);
  console.log("PASS",t.contract,"zero unresolved orders and recorded USDT fill fees", c.pages.fills.data.map(r=>r.native_trade_id));
}

const [c, other] = rows;
const t = target(c);
const settled = {
  binding: c.owner, net_movements: [{asset:"BTC",amount:"0.1"},{asset:"USDT",amount:"-10"}],
  remaining_lots: [{asset:"BTC",amount:"0.1"}], fill_fees: [], order_reserves: [], book_settlement_due: false,
};
if (process.argv.includes("--require-settlement")) {
  for (const entry of rows) {
    const {origin_inventory, recorded_charges, book_settlement_amounts, product, ...legacy} = entry.pages.orders.contract_economics;
    assert.equal(product ?? "SPOT", "SPOT");
    assert.deepEqual(legacy, {...settled, binding:entry.owner});
    if (origin_inventory !== undefined) assert.deepEqual(origin_inventory, [{
      asset:"BTC", quote:"USDT", held:"0.1", held_cost:"10", held_entry_fee:"0",
      elsewhere:"0", elsewhere_cost:"0", elsewhere_entry_fee:"0", transferred_out:"0", returned:"0",
    }]);
    if (recorded_charges !== undefined) assert.deepEqual(recorded_charges, []);
    if (book_settlement_amounts !== undefined) assert.deepEqual(book_settlement_amounts, []);
  }
}
const verify = (value, economics) => contractPage({...c.pages.orders,contract_economics:value},t,c.id,
  {section:"orders",offset:0,economics});
const snapshot = verify(settled);
const cut = snapshot.economics;
const order = c.pages.orders.data[0];
const service = {id:order.id, instrument:order.instrument, state:"FILLED", side:"BUY", price:"100",
  quantity:"0.1", filled:"0.1", reserved_cash:"0", reserved_qty:"0", reserved_fee:"0", liability:"NONE"};
const prefix = snapshot.page.durable_prefix;
const source = {order:service, durable_prefix:String(prefix), economic_sequence:String(prefix)};
{
  const fills = c.pages.fills;
  const next = {...fills,durable_prefix:prefix+1,durable_digest:"1".repeat(64)};
  const cursor = {section:"fills",offset:0,anchor:snapshot.anchor};
  const read = (page,options) => contractPage(page,t,c.id,options);
  let refreshFrom;
  assert.throws(() => read(next,cursor), e => {
    refreshFrom = e.anchor;
    return e instanceof AdvancedJournal;
  });
  const reopen = {section:"fills",offset:0,refreshFrom};
  const verified = read(next,reopen);
  assert.equal(coversService(verified,source),true);
  assert.equal(coversService(verified,{...source,durable_prefix:String(prefix+2)}),false);
  assert.equal(coversService(verified,undefined),false);
  assert.equal(read({...next,durable_prefix:prefix+2,durable_digest:"2".repeat(64)},reopen).page.section,"fills");
  for (const change of [{journal_stream:"other"}, {strategy_version:"other"}, {durable_digest:"3".repeat(64)},
    {durable_prefix:prefix}, {contract_id:"other"}, {offset:25}]) {
    assert.throws(() => read({...next,...change},reopen));
  }
  for (const change of [{journal_stream:"other"},{strategy_version:"other"},{durable_prefix:prefix}]) {
    assert.throws(() => read({...next,...change},cursor),e => !(e instanceof AdvancedJournal));
  }
  console.log("PASS new first page requires explicit refresh, same stream and version, no rollback, full Service coverage");
}
assert.deepEqual(selectedSettlement(snapshot,source), settled);
const derivative = {...settled, product:"PERP", remaining_lots:[],
  fill_fees:[{asset:"USDT",amount:"0.02"}], net_movements:[{asset:"USDT",amount:"-0.48"}],
  perpetual:{quote:"USDT", margin_added:"2.4", margin_released:"2.4", realized_pnl:"-0.46"}};
assert.deepEqual(selectedSettlement(verify(derivative), {...source,product:"PERP"}), derivative);
{
  const page = {...c.pages.orders, data:[{...order, product:"PERP"}], contract_economics:derivative};
  const receipt = {id:c.id, account:c.account, kind:"CONTINUOUS", strategy:t.strategy,
    receipt:"CONTRACT_COMMITTED", contract_id:t.contract, allocation_id:t.allocation, order_binding:page.order_binding};
  assert.deepEqual(perpetualHistoryTargets(page,receipt),new Map([[t.order,t]]));
  for (const change of [{id:other.id}, {account:"different"}, {allocation_id:"other"},
    {receipt:"SUBMISSION_UNKNOWN"}, {contract_id:other.owner.contract_id}, {order_binding:undefined},
    {order_binding:{...receipt.order_binding,grant_generation:2}}]) {
    assert.equal(perpetualHistoryTargets(page,{...receipt,...change}),undefined);
  }
  for (const change of [{contract_economics:settled}, {data:[order]}, {data:[]}, {account:"different"},
    {contract_economics:{...derivative,binding:other.owner}}, {data:[{...page.data[0],strategy:"manual"}]}]) {
    assert.equal(perpetualHistoryTargets({...page,...change},receipt),undefined);
  }
  console.log("PASS static perpetual receipt link and thirteen mismatched or incomplete inputs");
}
assert.equal(selectedSettlement(verify(derivative),source), null);
assert.equal(selectedSettlement(snapshot,{...source,product:"PREDICTION_CLAIM"}),null);
const claim = {...settled, product:"PREDICTION_CLAIM", remaining_lots:[{asset:"YES",amount:"6"}],
  net_movements:[{asset:"YES",amount:"10"},{asset:"USD",amount:"-5.01"}], fill_fees:[{asset:"USD",amount:"0.01"}]};
assert.deepEqual(selectedSettlement(verify(claim),{...source,product:"PREDICTION_CLAIM"}),claim);
const funding = {allocated:2, excluded_book:1, unassigned_account:1, received:"0.04", paid:"0.00000002"};
const income = verify({...derivative, funding});
const posted = selectedSettlement(income, {...source, product:"PERP"});
assert.deepEqual(posted.funding, funding);
assert.deepEqual(posted.net_movements, derivative.net_movements);
assert.throws(()=>verify({...derivative, funding:{...funding, paid:"0.02"}}, income.economics));
for (const invalid of [null,{...funding,allocated:0},{...funding,received:"-2"},{...funding,paid:"0.000000001"}])
  assert.throws(()=>verify({...derivative,funding:invalid}));
const redemption = {allocated:1, excluded_book:2, burned:[{asset:"YES",amount:"4"}],
  received:[{asset:"USD",amount:"4"}], fees:[{asset:"POL",amount:"0.00000002"}],
  book_reserved:[{asset:"YES",amount:"1.5"}]};
const redeemed = selectedSettlement(verify({...claim,redemption}), {...source,product:"PREDICTION_CLAIM"});
assert.deepEqual(redeemed.redemption,redemption);
assert.deepEqual(redeemed.net_movements,claim.net_movements);
assert.deepEqual(redeemed.fill_fees,claim.fill_fees);
assert.deepEqual(redeemed.order_reserves,[]);
for (const invalid of [{...redemption,burned:[]},{...redemption,allocated:0},
  {...redemption,book_reserved:[...redemption.book_reserved,...redemption.book_reserved]}])
  assert.throws(()=>verify({...claim,redemption:invalid}));
assert.throws(()=>verify({...claim,funding}));
assert.throws(()=>verify({...derivative,redemption}));
console.log("PASS posted funding, redemption proceeds, native fees and pending book shares stay separate from fills");
for (const bad of [{product:"SPOT"}, {perpetual:undefined}, {remaining_lots:settled.remaining_lots},
  {net_movements:[{asset:"USDT",amount:"-0.46"}]}, {order_reserves:[{asset:"BTC",amount:"1"}]},
  {perpetual:{...derivative.perpetual, margin_added:"-1"}}, {product:"OTHER"}]) {
  assert.throws(()=>verify({...derivative,...bad}));
}
console.log("PASS claim holdings, margin flows, P&L and product mismatch");
assert.deepEqual(selectedSettlement(snapshot,{...source, economic_sequence:undefined}),settled);
assert.deepEqual(selectedSettlement(snapshot,{...source, durable_prefix:String(prefix-1),
  economic_sequence:String(prefix-1)}),settled);
for (const cursor of ["durable_prefix","economic_sequence"]) {
  for (const value of [String(prefix+1),"0","01","1.5","-1",String(prefix)+"x","9007199254740993",null,prefix])
    assert.equal(selectedSettlement(snapshot,{...source,[cursor]:value}), null);
}
assert.equal(selectedSettlement(snapshot,{order:service}), null);
console.log("PASS unchanged selected buy cannot validate a lagging Journal, newer history remains readable");
assert.equal(selectedSettlement(snapshot,undefined), null);
for (const change of [{id:other.pages.orders.data[0].id}, {filled:"0.04"}, {state:"PARTIALLY_FILLED"},
  {reserved_cash:"1"}, {reserved_fee:"1"}, {liability:"BOOK_SETTLEMENT_DUE"}])
  assert.equal(selectedSettlement(snapshot,{...source,order:{...service,...change}}), null);
console.log("PASS selected Service order required, stale or unavailable observations suppress the summary");
assert.equal(verify(settled,cut).economics,cut);
assert.throws(()=>verify(undefined,cut));
assert.throws(()=>verify({...settled,remaining_lots:[]},cut));
for (const invalid of [
  {binding:other.owner}, {binding:{...c.owner,execution_id:"ticket"}}, {remaining_lots:null},
  {fill_fees:[{asset:"BTC",amount:"-1"}]}, {net_movements:[...settled.net_movements,...settled.net_movements]},
  {order_reserves:[{asset:"USDT",amount:"1.000000001"}]}, {book_settlement_due:1},
]) assert.throws(()=>verify({...settled,...invalid}));
console.log("PASS exact original settlement, generation isolation, fixed amounts and immutable totals");
const lot = {asset:"BTC", quote:"USDT", held:"0.08", held_cost:"8", held_entry_fee:"0.001",
  elsewhere:"0.02", elsewhere_cost:"2", elsewhere_entry_fee:"0.0002", transferred_out:"0.15", returned:"0.13"};
const second = {...lot, quote:"USDC", held:"0.02", held_cost:"2", held_entry_fee:"0",
  elsewhere:"0", elsewhere_cost:"0", elsewhere_entry_fee:"0", transferred_out:"0", returned:"0"};
const inventory = {...settled, origin_inventory:[lot,second]};
const traced = verify(inventory);
assert.deepEqual(selectedSettlement(traced,source),inventory);
assert.throws(()=>verify({...inventory,origin_inventory:[{...lot,returned:"0.12"},second]},traced.economics));
for (const invalid of [null, [], [lot], [lot,{...second,quote:"USDT"}], [lot,{...second,elsewhere_cost:"1"}],
  [lot,{...second,held:"0.02000001"}], [lot,{...second,returned:undefined}], [lot,{...second,quote:""}],
  [lot,{...second,transferred_out:"-1"}], [lot,{...second,held_entry_fee:"0.000000001"}]])
  assert.throws(()=>verify({...settled,origin_inventory:invalid}));
console.log("PASS original and transferred lots, repeated transfers, exact holdings by asset and immutable snapshot");
const fee = {asset:"USDT",amount:"0.00000001"};
const charge = {...fee, amount:"0.00120001"};
const charged = {...inventory,fill_fees:[fee],recorded_charges:[charge,{asset:"BTC",amount:"0.00000003"}]};
const feeSnapshot = verify(charged);
assert.deepEqual(selectedSettlement(feeSnapshot,source),charged);
assert.throws(()=>verify({...charged,recorded_charges:[fee]},feeSnapshot.economics));
for (const bad of [null, [], [charge,charge], [{...charge,asset:"BTC"}], [{...charge,amount:"0.000000001"}],
  [{...charge,amount:"-1"}], [{...charge,amount:"0"}]]) assert.throws(()=>verify({...charged,recorded_charges:bad}));
assert.throws(()=>verify({...charged,fill_fees:[{...fee,amount:"0.00120002"}]}));
console.log("PASS recorded charges include attributable fees by asset and remain fixed across pages");
const debt = {...charged, book_settlement_due:true, book_settlement_amounts:[fee,{asset:"BTC",amount:"0.01"}]};
const outstanding = verify(debt);
assert.equal(unresolvedOrders(outstanding),0);
assert.deepEqual(selectedSettlement(outstanding,source),debt);
assert.throws(()=>verify({...debt,book_settlement_amounts:[fee]},outstanding.economics));
assert.throws(()=>verify({...debt,book_settlement_due:false}));
for (const bad of [null, [], [fee,fee], [{...fee,amount:"0"}], [{...fee,amount:"-0.1"}]])
  assert.throws(()=>verify({...debt,book_settlement_amounts:bad}));
verify({...settled,book_settlement_due:true});
verify({...settled,book_settlement_amounts:[]});
console.log("PASS shared unsettled amounts agree with the book flag and stay separate from order obligations");
const synthetic = Array.from({length:26}, (_, i) => ({
  ...c.pages.fills.data[0], fill_digest:(i+1).toString(16).padStart(64,"0"), native_trade_id:String(i),
  fee_asset:i===25?"pUSD":i<2?"USDT":"BTC",
  fee:i===25?"0.01":i===0?"9007199254740993.00000001":i===1?"0.00000008":"0.00000002",
}));
const page = offset => ({...c.pages.fills, data:synthetic.slice(offset,offset+25), offset, total:26,
  next_offset:offset===0?25:null, execution_metrics:{...c.pages.fills.execution_metrics,fills:26}});
const first = contractPage(page(0), t, c.id, {section:"fills",offset:0});
const last = contractPage(page(25), t, c.id, {section:"fills",offset:25,anchor:first.anchor,priorKeys:first.keys,total:26});
for (const current of [first,last]) {
  const reads=[];
  const result = await contractFillFees(current,t,c.id,async offset => {reads.push(offset);return page(offset);},signal);
  assert.deepEqual(reads,current===first?[25]:[0]);
  assert.deepEqual(result,[{asset:"BTC",amount:"0.00000046"},{asset:"USDT",amount:"9007199254740993.00000009"},
                           {asset:"pUSD",amount:"0.01"}]);
}
console.log("PASS full 26-fill totals from either page, three independent assets, exact eight decimals above 2^53");
for (const change of [
  {account:"second"}, {id:other.id}, {contract_id:"successor"}, {order_binding:other.pages.fills.order_binding},
  {durable_digest:"f".repeat(64)}, {durable_prefix:999}, {financial_revision:99}, {total:27},
  {offset:24}, {next_offset:26}, {data:[]}, {execution_metrics:{orders:2,fills:26}},
  {execution_metrics:{orders:1,fills:26,unresolved_orders:1}},
]) {
  await assert.rejects(contractFillFees(first,t,c.id,async n=>({...page(n),...change}),signal));
}
for (const change of [
  {fee:null}, {fee:1}, {fee:"0.000000001"}, {fee:"-0.2"}, {fee:"2e2"}, {fee:"9".repeat(31)},
  {fee_asset:""}, {fee_asset:" BTC"}, {native_trade_id:""}, {native_trade_id:"0"},
  {fill_digest:synthetic[0].fill_digest}, {order_id:target(other).order},
]) {
  await assert.rejects(contractFillFees(first,t,c.id,async n=>({...page(n),data:[{...synthetic[25],...change}]}),signal));
}
const interrupted = new AbortController();
interrupted.abort();
await assert.rejects(contractFillFees(first,t,c.id,never,interrupted.signal),{name:"AbortError"});
console.log("PASS no partial totals on foreign, stale, malformed, skipped, duplicated or interrupted pages");

function obligation(liability,n) {
  const original=c.pages.orders;
  const candidate={...original, execution_metrics:{...original.execution_metrics,unresolved_orders:n},
    data:[{...original.data[0],state:"FILLED",liability}]};
  return unresolvedOrders(contractPage(candidate,t,c.id,{section:"orders",offset:0}));
}
assert.equal(obligation("BOOK_SETTLEMENT_DUE",0),0);
assert.equal(obligation("SETTLEMENT_PENDING",1),1);
assert.equal(obligation("SETTLEMENT_PENDING",0),null);
assert.equal(obligation("NONE",1),null);
for (const absent of [null,undefined,false,1.5,2,-1]) assert.equal(obligation("UNKNOWN",absent),null);
console.log("PASS terminal pending order, separate book debt, unavailable and contradictory counts");
