// Pure React rendering and the real form serializer. No account, Tauri or broker.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { createElement } = require("react");
const { renderToStaticMarkup } = require("react-dom/server");
const ts = require("typescript");

function component(name, extension = ".tsx") {
  const source = readFileSync(join(__dirname, "../src/pages/lane", name + extension), "utf8");
  const output = ts.transpileModule(source, { compilerOptions: {
    target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX
  }}).outputText;
  const api = {};
  const resolve = id => id === "./fundingReturns" ? component("fundingReturns", ".ts") : require(id);
  new Function("require", "exports", "FormData", output)(resolve, api,
    class extends Map { constructor(fields) { super(Object.entries(fields)); } });
  return api;
}

const { fundingInput, FundingForm } = component("FundingForm");
const { FundingFormReview } = component("FundingFormReview");
const t = zh => zh;
const source = {strategy_id:"A", allocation_id:"book-A", task_id:"desktop",
  returnable:"350", principal:"300", surplus:"50", allow_additional_principal:true};
const existing = {...source, strategy_id:"B", allocation_id:"book-B"};
const view = {
  asset:"pUSD", tasks:["desktop"], strategies:["A","B","C"], books:[source,existing],
  allocation_targets:{C:"desktop"}, grant:{principal_limit:"1000",shared_budget:true,committed:"800",expires_at_ms:Date.now()+86400000,groups:{
    desktop:{strategies:["A","B","C"],max_principal:"1000",targets:["A","B","C"],allow_additional_principal:true}
  }}
};
const request = (action, fields, book) => fundingInput(fields, {t, action, view, book});
const render = (action, props={}) => renderToStaticMarkup(createElement(FundingForm, {t,action,view,...props}));

const riskFields = {scope:"strategy:desk-tickets",strategy:"A",metric:"drawdown_bps",amount:"12.34",reason:"调整"};
for (const [action, details] of [
  ["risk_set",{metric:"drawdown_bps",value:"1234"}], ["risk_disable",{metric:"drawdown_bps"}], ["risk_resume",{}]
]) {
  for (const scope of ["account","strategy:desk-tickets"]) {
    assert.deepEqual(request(action,{...riskFields,scope}),{action,scope,reason:"调整",...details});
  }
  assert.deepEqual(request(action,riskFields,source),{action,scope:"strategy:A",strategy_id:"A",allocation_id:"book-A",reason:"调整",...details});
  assert.throws(()=>request(action,{...riskFields,scope:"strategy:A"}));
  assert.throws(()=>request(action,{...riskFields,reason:"界".repeat(171)}));
  assert.throws(()=>request(action,{...riskFields,reason:""}));
  assert.equal(request(action,{...riskFields,reason:"界".repeat(170)+"ab"}).reason.length,172);
  const html = render(action,{strategyId:"B"});
  assert.match(html,/name="scope"/);
  assert.doesNotMatch(html,/name="strategy"/);
  assert.equal(html.includes('name="metric"'),action!=="risk_resume");
  assert.equal(html.includes('name="amount"'),action==="risk_set");
}
const riskChanges = {scope:"strategy:desk-tickets",metric:"drawdown_bps",before:"500",value:"1000",reason:"调整",revision:"2",immediate_trigger:"NO",grant_id:"g",grant_generation:"3",financial_revision:"4"};
const riskReview = renderToStaticMarkup(createElement(FundingFormReview,{zh:false,review:{action:"risk_set",changes:riskChanges,warnings:[],expires_at_ms:2000000000000}}));
for (const key of Object.keys(riskChanges)) assert.ok(riskReview.includes("<dt>"+key.replaceAll("_"," ")+"</dt>"));
assert.match(riskReview,/Manual · strategy:desk-tickets/);
assert.match(riskReview,/10%/);
console.log("PASS owner risk scopes, serialized action fields, UTF-8 reasons and review");
const grant = render("authorize",{view:{asset:"pUSD", tasks:[], strategies:[],books:[]}});
assert.doesNotMatch(grant, /name="(task|limit|rate|period|grant_id|allocation_id)"/);
for (const field of ["strategy","extra","amount","days","add","rotate"]) assert.ok(grant.includes('name="'+field+'"'));
const fields = {strategy:"A",extra:"B\r\nC",amount:"9007199254740993.00000001",days:"1"};
const owner = request("authorize",fields);
assert.deepEqual(owner.strategy_ids,["A","B","C"]);
assert.equal(owner.task_limit,fields.amount);
assert.equal(owner.max_principal,fields.amount);
assert.equal(owner.allow_additional_principal,false);
assert.equal(owner.allow_rotation,false);
assert.throws(()=>request("authorize",{...fields,extra:"A"}));
assert.throws(()=>request("authorize",{...fields,amount:"0.000000001"}));
const approved = request("authorize",{...fields,add:"on",rotate:"on"});
assert.ok(approved.allow_rotation && approved.allow_additional_principal);
const oldEnd = view.grant.expires_at_ms;
const localTime = ms => new Date(ms - new Date(ms).getTimezoneOffset()*60000).toISOString().slice(0,-1);
for (const [amount,offset] of [["1200",0],["800",0],["1000",0],["1000",-3600000],["800",86400000]]) {
  assert.deepEqual(request("renew",{amount,deadline:localTime(oldEnd+offset)}),
    {action:"renew",max_principal:amount,expires_at_ms:String(oldEnd+offset)});
}
assert.throws(()=>request("renew",{amount:"800",deadline:localTime(Date.now()-1)}));
const renewal = render("renew");
assert.match(renewal,/含历史亏损/);
assert.match(renewal,/800/);
assert.match(renewal,/name="amount" value="1000"/);
assert.match(renewal,/name="deadline"/);
assert.doesNotMatch(renewal,/name="(add|rotate|strategy|group0)"/);
view.grant.expired = true;
assert.throws(()=>request("renew",{amount:"1200",deadline:localTime(oldEnd)}));
view.grant.shared_budget = false;
assert.match(render("renew"),/name="group0"/);
const renewalWithGroup = request("renew",{amount:"900",group0:"820",deadline:localTime(oldEnd+1000)});
assert.deepEqual(renewalWithGroup.task_limits,{desktop:"820"});
assert.equal(renewalWithGroup.max_principal,"900");
console.log("PASS owner scope, combined budget and deadline review, earlier future expiry, independent group limits");

for (const action of ["return","exit"]) {
  const html = render(action,{book:source});
  assert.match(html,/全部转出/);
  assert.match(html,/350/);
  for (const amount of ["15","55","350"]) {
    assert.deepEqual(request(action,{amount,other_cash:"123"},source),{action,amount,allocation_id:"book-A"});
  }
}
const first = {strategy1:"B",amount1:"15"};
const one = request("split",first,{...source,allow_additional_principal:false});
assert.deepEqual(one.allocations,[{strategy_id:"B",allocation_id:"book-B",amount:"15",allow_additional_principal:true}]);
const two = request("split",{...first,strategy2:"C",amount2:"8"},source);
assert.equal(two.allocations[1].strategy_id,"C");
assert.equal(two.allocations[1].allow_additional_principal,false);
assert.notEqual(two.allocations[1].allocation_id,existing.allocation_id);
assert.throws(()=>request("split",{...first,strategy2:"B",amount2:"2"},source));
const review = {action:"return",warnings:[],expires_at_ms:2000000000000,
  changes:{amount:"55",principal_amount:"5",other_cash:"50",grant_before:"700",grant_after:"705"}};
const markup = renderToStaticMarkup(createElement(FundingFormReview,{review,zh:true}));
for (const [label, amount] of [["本次总额","55"],["其中本金","5"],["其中盈余","50"]]) {
  assert.ok(markup.includes("<dt>"+label+"</dt><dd>"+amount+"</dd>"));
}
console.log("PASS gross partial and full transfers, existing and new targets, itemized review");

const { FundingPerformance } = component("FundingPerformance");
for (const zh of [true, false]) {
  const show = profit => renderToStaticMarkup(createElement(FundingPerformance, {
    zh, view: {...view, stage: "READY"},
    book: {...source, initial_principal: "100", quote_realized_net: "40", profit}
  }));
  const unknown = show(null);
  assert.ok(unknown.includes(zh ? "净收益暂不可核实" : "Net profit is unavailable"));
  assert.ok(unknown.includes("<strong>—</strong>"));
  assert.ok(!unknown.includes("40.00%"));
  assert.ok(show("-2").includes("<strong>-2.00%</strong>"));
}
console.log("PASS bilingual rendering for unvalued fees and verified net return");
