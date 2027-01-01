// Pure React rendering and the real form serializer. No account, Tauri or broker.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { createElement } = require("react");
const { renderToStaticMarkup } = require("react-dom/server");
const ts = require("typescript");

function component(name, extension = ".tsx", mocks = {}) {
  const source = readFileSync(join(__dirname, "../src/pages/lane", name + extension), "utf8");
  const output = ts.transpileModule(source, { compilerOptions: {
    target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX
  }}).outputText;
  const api = {};
  const resolve = id => mocks[id] ?? (id === "./fundingReturns" ? component("fundingReturns", ".ts") : require(id));
  new Function("require", "exports", "FormData", output)(resolve, api,
    class extends Map { constructor(fields) { super(Object.entries(fields)); } });
  return api;
}

const { fundingInput, FundingForm, allocationTotal, positionExit } = component("FundingForm");
const { FundingFormReview, matchesDeadlineReview, matchesPositionReview, renewalText, renewalAllowsRevision } = component("FundingFormReview");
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

const large = "9007199254740993.00000001";
const multi = {...view,stage:"READY",tasks:["desktop","second"],strategies:["A","B","C","D"],
  grant:{...view.grant,groups:{...view.grant.groups,second:{strategies:["D"]}}},
  allocation_targets:{C:"desktop",D:"second"},aggregate_allocatable:"9007199254741000",
  allocatable_by_task:{desktop:large,second:"7.25"}};
const allocate = (strategy,amount,snapshot=multi) =>
  fundingInput({strategy,amount},{t,action:"allocate",view:snapshot});
const dialog = (strategyId,props={}) => render("allocate",{strategyId,view:multi,...props});
assert.equal(allocationTotal(multi),multi.aggregate_allocatable);
assert.equal(allocationTotal({...multi,aggregate_allocatable:"0"}),"0");
assert.equal(allocationTotal({...multi,stage:"STALE"}),null);
assert.equal(allocationTotal({...multi,aggregate_allocatable:undefined}),null);
assert.equal(allocationTotal({...multi,aggregate_allocatable:"unknown"}),null);
for (const id of [undefined,"A","unknown","constructor"])
  assert.doesNotMatch(dialog(id),/所选任务|name="add"|900719925474|7\.25/);
assert.match(dialog("C"),/所选任务可分配上限 · desktop · 9007199254740993\.00000001/);
assert.match(dialog("D",{t:(_,en)=>en}),/Selected Task limit · second · 7\.25/);
assert.match(dialog("D"),/<option selected="">D<\/option>/);
assert.doesNotMatch(dialog("D"),/900719925474|name="add"/);
assert.doesNotMatch(dialog("D",{stale:true}),/7\.25/);
assert.equal(allocate("C",large).task_id,"desktop");
assert.equal(allocate("D","7.25000000").task_id,"second");
assert.throws(()=>allocate("C","9007199254740993.00000002"),/超过/);
assert.throws(()=>allocate("D","7.25000001"),/超过/);
assert.throws(()=>allocate("unknown","1"));
for (const limits of [{},Object.create({second:"7.25"}),{second:"unknown"},{second:"-1"}]) {
  const snapshot = {...multi,allocatable_by_task:limits};
  assert.throws(()=>allocate("D","1",snapshot),/无法核实/);
  assert.doesNotMatch(dialog("D",{view:snapshot}),/7\.25|900719925474/);
}
const zero = {...multi,allocatable_by_task:{second:"0"}};
assert.match(dialog("D",{view:zero}),/second · 0 pUSD/);
assert.throws(()=>allocate("D","0.00000001",zero),/超过/);
const ambiguous = {...multi,grant:{groups:{...multi.grant.groups,second:{strategies:["C","D"]}}}};
assert.doesNotMatch(dialog("C",{view:ambiguous}),/所选任务|name="add"/);
assert.throws(()=>allocate("C","1",ambiguous));
const legacy = {...view,stage:"READY",allocatable:"15"};
assert.equal(allocationTotal(legacy),"15");
assert.match(dialog(undefined,{view:legacy}),/desktop · 15 pUSD/);
assert.equal(allocate("C","15",legacy).task_id,"desktop");
assert.throws(()=>allocate("D","1",legacy));
const unverified = {...multi,allocatable_by_task:undefined};
assert.doesNotMatch(dialog("D",{view:unverified}),/900719925474|7\.25/);
assert.equal(allocate("D","1",unverified).task_id,"second");
console.log("PASS finite totals, bilingual selected Task limits, exact precision and missing or ambiguous targets");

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
const desk = {environment:"live", account_id:"controlled", stage:"READY", asset:"USDT", tasks:[],
  strategies:[], books:[], blocked_reasons:[], missing_evidence:[], allowed_actions:["authorize"],
  grant_switches_available:true};
const authorize = (values, snapshot=desk) => fundingInput(values,{t,action:"authorize",view:snapshot});
const switches = render("authorize",{view:desk});
assert.equal(switches.match(/role="switch" checked=""/g)?.length,2);
assert.match(switches,/名单共享的任务本金上限/);
assert.match(render("authorize",{view:desk,t:(_,en)=>en}),/Limit total grant principal.*Set a grant deadline/);
assert.doesNotMatch(switches,/name="(principal_mode|deadline_mode)"/);
for (const patch of [{grant_switches_available:false},{grant_switches_available:undefined},
  {grant_switches_available:"true"},{environment:"paper"},{allowed_actions:[]},{grant:view.grant}]) {
  const snapshot = {...desk,...patch};
  assert.doesNotMatch(render("authorize",{view:snapshot}),/role="switch"/);
  for (const mode of ["principal_mode","deadline_mode"]) assert.throws(()=>authorize({...fields,[mode]:"OFF"},snapshot));
}
for (const principal of [true,false]) for (const deadline of [true,false]) {
  const values = {strategy:"A",amount:large,...(principal ? {} : {principal_mode:"OFF"}),
    ...(deadline ? {days:"1"} : {deadline_mode:"OFF"})};
  const start = Date.now();
  const input = authorize(values);
  assert.equal(input.task_limit,large);
  assert.deepEqual(input.max_principal,principal ? large : {mode:"OFF"});
  if (deadline) {
    assert.match(input.expires_at_ms,/^\d+$/);
    assert.ok(Number(input.expires_at_ms)>=start+86400000 && Number(input.expires_at_ms)<=Date.now()+86400000);
  } else assert.deepEqual(input.expires_at_ms,{mode:"OFF"});
  for (const amount of ["",undefined,"0","OFF","0.000000001"]) assert.throws(()=>authorize({...values,amount}));
  assert.equal(input.allow_rotation || input.allow_additional_principal,false);
}
assert.throws(()=>authorize({strategy:"A",amount:"100"}));
for (const mode of ["principal_mode","deadline_mode"])
  for (const value of ["0","off",false,""]) assert.throws(()=>authorize({...fields,[mode]:value}));
console.log("PASS controlled initial switches, explicit OFF wire objects, four combinations and mandatory finite Task limit");

const totalOff = {...view.grant,grant_id:"g",grant_generation:"3",shared_budget:false,principal_limit:undefined,
  principal_limit_disabled:true,deadline_disabled:false};
const termOff = {...totalOff,deadline_disabled:true,expires_at_ms:undefined};
const renew = (grant,delta,extra={}) => fundingInput({deadline:localTime(oldEnd+delta),...extra},
  {t,action:"renew",view:{...view,grant}});
const extension = render("renew",{view:{...view,grant:totalOff}});
assert.match(extension,/总额上限已关闭.*name="deadline"/);
assert.doesNotMatch(extension,/role="switch"|name="(amount|group0)"/);
for (const delta of [0,1,86400000,2*86400000]) assert.deepEqual(renew(totalOff,delta,{amount:"1",group0:"1"}),
  {action:"renew",expires_at_ms:String(oldEnd+delta)});
assert.throws(()=>renew(totalOff,-1));
assert.throws(()=>renew({...totalOff,expired:true},86400000));
assert.throws(()=>renew(termOff,86400000));
assert.doesNotMatch(render("renew",{view:{...view,grant:termOff}}),/name="deadline"|Invalid Date/);
assert.ok(!renewalAllowsRevision(termOff,termOff));
assert.ok(!renewalAllowsRevision(totalOff,{...totalOff,principal_limit_disabled:false}));
assert.ok(renewalAllowsRevision(totalOff,{...totalOff,committed:"900"}));
const contract = (grant,minutes) => fundingInput({strategy:"A",kind:"CONTINUOUS",minutes},
  {t,action:"contract_check",view:{...view,grant}});
assert.throws(()=>contract(totalOff,"1441"));
assert.throws(()=>contract({...termOff,deadline_disabled:undefined},"1441"));
assert.throws(()=>contract({...termOff,expires_at_ms:oldEnd},"1441"));
assert.throws(()=>contract(termOff,"0"));
assert.throws(()=>contract(termOff,undefined));
assert.match(contract(termOff,"1441").expires_at_ms,/^\d+$/);
assert.match(render("contract_check",{view:{...view,grant:termOff}}),/合同仍须设定有效期/);
console.log("PASS extension only for a finite grant deadline, no budget changes with total off, independent contract deadline");

const dayMs = 86400000;
const extendable = {...totalOff,expired:false,revoked:false,extension_available:true,
  expires_at_ms:Date.UTC(2040,2,10,12,0,0,243)};
const presetView = (grant,patch={}) => ({...desk,grant,grant_switches_available:undefined,allowed_actions:["renew"],...patch});
const extensionForm = (snapshot,props={}) => render("renew",{view:snapshot,t:(_,en)=>en,...props});
const shortcut = (snapshot,end,stale=false) => fundingInput({extension_deadline:String(end),amount:"9999",group0:"9000"},
  {t,view:snapshot,action:"renew",stale});
for (const grant of [extendable,{...extendable,principal_limit:"1000",principal_limit_disabled:false}]) {
  const snapshot = presetView(grant);
  const html = extensionForm(snapshot);
  assert.match(html,/selected=""[^>]*>Custom<.*Add 24 hours to the current deadline.*Add 48 hours to the current deadline/);
  assert.match(html,/type="datetime-local".*name="deadline"/);
  assert.doesNotMatch(html,/type="submit"|name="extension_deadline"/);
  assert.match(extensionForm(snapshot,{t}),/自定义.*延长 24 小时.*延长 48 小时/);
  for (const hours of [24,48]) {
    const end = grant.expires_at_ms + hours*3600000;
    assert.ok(html.includes('value="'+end+'"'));
    const input = shortcut(snapshot,end);
    assert.deepEqual(input,{action:"renew",expires_at_ms:String(end)});
    const changes = {grant_id:grant.grant_id,grant_generation:grant.grant_generation,operation:"EXTEND_GRANT",
      previous_expires_at_ms:String(grant.expires_at_ms),expires_at_ms:String(end)};
    assert.ok(matchesDeadlineReview(input,grant,{changes}));
    for (const patch of [{operation:"RENEW"},{operation:"UNCHANGED"},{grant_id:"different"},{grant_generation:"4"},
      {previous_expires_at_ms:String(grant.expires_at_ms+1)},{expires_at_ms:String(end+1)}]) {
      assert.ok(!matchesDeadlineReview(input,grant,{changes:{...changes,...patch}}));
    }
    assert.throws(()=>shortcut(presetView({...grant,expires_at_ms:grant.expires_at_ms+1}),end));
    assert.throws(()=>shortcut(snapshot,end,true));
  }
  assert.throws(()=>shortcut(snapshot,grant.expires_at_ms+dayMs+1));
  assert.doesNotMatch(extensionForm(snapshot,{stale:true}),/Add 24 hours|Add 48 hours/);
}
for (const snapshot of [
  ...[{extension_available:undefined},{extension_available:false},{extension_available:"true"},{deadline_disabled:true},
    {expired:true},{revoked:true},{expires_at_ms:Date.now()-1},{expires_at_ms:Number.MAX_SAFE_INTEGER+1},
    {expires_at_ms:8640000000000000},{expires_at_ms:undefined}].map(patch=>presetView({...extendable,...patch})),
  presetView(extendable,{environment:"paper"}),presetView(extendable,{stage:"STALE"}),presetView(extendable,{allowed_actions:[]})
]) {
  assert.doesNotMatch(extensionForm(snapshot),/Add 24 hours|Add 48 hours|Invalid Date/);
  assert.throws(()=>shortcut(snapshot,snapshot.grant.expires_at_ms+dayMs));
}
const nearMax = presetView({...extendable,expires_at_ms:8640000000000000-dayMs});
assert.match(extensionForm(nearMax),/Add 24 hours/);
assert.doesNotMatch(extensionForm(nearMax),/Add 48 hours/);
assert.throws(()=>shortcut(nearMax,8640000000000000+dayMs));
console.log("PASS 24/48 hour manual extensions from exact granted deadline, proof, scope, range and review guards");

const offReview = {action:"allocate",expires_at_ms:oldEnd,warnings:[],changes:{max_principal:"OFF",
  previous_expires_at_ms:"OFF",expires_at_ms:"OFF",grant_before:"OFF",grant_after:"OFF",limited_by:"manual, service",
  maximum:"9200",task_limits:JSON.stringify({desktop:{max_principal:"9999"}})}};
for (const zh of [true,false]) {
  const html = renderToStaticMarkup(createElement(FundingFormReview,{review:offReview,zh}));
  assert.equal(html.split(zh?"总额上限已关闭":"Total cap off").length-1,3);
  assert.equal(html.split(zh?"授权不设期限":"No grant deadline").length-1,2);
  assert.match(html,zh?/手动可用、服务剩余额度/:/Manual free, Remaining service capacity/);
  assert.match(html,zh?/预览截止.*<summary>/:/Review expires.*<summary>/);
  assert.match(html,/9200.*9999/);
  assert.doesNotMatch(html,/Invalid Date|>OFF</);
}
let snapshot;
const { FundingPage } = component("FundingPage",".tsx",{
  "@tanstack/react-query":{useQueryClient:()=>({}),useQuery:({queryKey})=>queryKey[0]==="funding"?{data:snapshot}:{}},
  "../AccountBalance":component("../AccountBalance"), "../../fundingApi":{}, "../../personalAccounts":{serviceStatusLabel:()=>"Available"}, "./FundingFlow":{}, "./Funding.css":{}, "./FundingPerformance":{},
  "./FundingForm":{allocationTotal,positionExit}, "../../refresh":{useAutoQuery:()=>({}),useEconomicRefresh:()=>{},useRefreshSettings:()=>({})}
});
function overview(grant,language="en") {
  snapshot={...desk,grant,grant_switches_available:undefined,allowed_actions:["renew","revoke"],aggregate_allocatable:"148.25"};
  return renderToStaticMarkup(createElement(FundingPage,{scope:desk,controlled:true,language}));
}
assert.match(overview(totalOff),/Total cap off.*148\.25.*800.*Extend grant deadline/);
assert.match(overview(termOff,"zh"),/总额上限已关闭.*148\.25.*800.*授权不设期限.*撤销授权/);
assert.doesNotMatch(overview(termOff),/Invalid Date|Extend grant deadline|Budget and expiry/);
assert.doesNotMatch(overview({}),/Total cap off|No grant deadline|Invalid Date/);
assert.match(overview(view.grant),/1,000.*Budget and expiry/);
console.log("PASS bilingual OFF review, verified capacity, separate review expiry, unknown terms and overview actions");
function liveOverview(patch = {}, language = "en") {
  snapshot = {...desk, manual_free:"5", account_available:"16", account_available_until_ms:Date.now()+60000,
    personal:{product:"SPOT",connected:true,stopped:false,sync_ready:true,next_step:"CHECK_ACTIVITY"}, ...patch};
  return renderToStaticMarkup(createElement(FundingPage,{scope:desk,language}));
}
assert.match(liveOverview(), /Available balance 16 USDT.*Manual book balance<\/dt><dd>5/);
assert.match(liveOverview({account_available:"0"}, "zh"), /账户可用余额 0 USDT/);
assert.doesNotMatch(liveOverview({grant:view.grant}), /Grant remaining/);
assert.match(liveOverview({grant:view.grant}), /Strategy grant limit.*Limits and grant.*Allocated principal/);
const directBook = liveOverview({books:[{...source, account_task_v1:"desktop", allowed_actions:[],
  blocked_reasons:[], committed:"0", deployed:"13", principal:"0", profit:"-1.5"}]});
assert.match(directBook, /Deployed<\/span><b>13<\/b>.*Account balance/);
assert.doesNotMatch(directBook, /Book trading limit|Return on initial principal|Top-up limit/);
for (const patch of [{account_available:null}, {account_available:"1e2"}, {stage:"STALE"}, {stage:"PENDING"},
    {account_available_until_ms:Date.now()-1}, {account_available_until_ms:undefined}]) {
  assert.match(liveOverview(patch), /Available balance — Unverified/);
}
console.log("PASS service balance distinct from manual cash, verified zero, missing, stale and pending reads");

const { ServiceBalance } = component("../AccountBalance");
const cash = {asset:"pUSD", available:"0.01", venue_free:"20.33", desk_free:"20.11", shared_free:"0",
  reserved:"0.22", ledger_free:"20.11", external_hold:"20", external_fee_bound:"0.1"};
const prediction = {asset:cash.asset, account_available:cash.available, account_cash:cash,
  personal:{product:"PREDICTION_CLAIM",connected:true,stopped:false,sync_ready:true,next_step:"CHECK_ACTIVITY",
    account_snapshot:{asset:cash.asset, observed_at_ms:Date.now(), available:cash.venue_free,
      external_hold:cash.external_hold, external_fee_bound:cash.external_fee_bound}}};
function settingsBalance(language, patch = {}) {
  return renderToStaticMarkup(createElement(ServiceBalance, {language, details:true, account:{
    credential_revision:2,service_status:"needs_review",
    local_read:{cash,expires_at_ms:Date.now()+60000,trusted:true,finished:3,matched:3,...patch}}}));
}
for (const language of ["zh","en"]) {
  const zh = language === "zh";
  const funds = liveOverview(prediction,language);
  for (const html of [funds, settingsBalance(language)]) {
    assert.match(html,zh ? /账户可用余额 0\.01 pUSD.*交易所可用 20\.33 pUSD.*本机订单预占 0\.22 pUSD/
      : /Available balance 0\.01 pUSD.*Exchange available 20\.33 pUSD.*Local order reserves 0\.22 pUSD/);
    assert.match(html,zh ? /外部挂单本金 20 pUSD.*外部挂单手续费上限 0\.1 pUSD.*账本可用 20\.11 pUSD/
      : /External order principal 20 pUSD.*External order fee cap 0\.1 pUSD.*Ledger free 20\.11 pUSD/);
  }
  assert.match(funds, zh ? /外部挂单手续费上限<\/dt><dd>0\.1<\/dd>/ : /External order fee cap<\/dt><dd>0\.1<\/dd>/);
  assert.match(settingsBalance(language,{cash:{...cash,external_fee_bound:null}}),
    zh ? /外部挂单手续费上限 —/ : /External order fee cap —/);
  for (const html of [settingsBalance(language,{expires_at_ms:Date.now()-1}),settingsBalance(language,{matched:2}),
      liveOverview({...prediction,account_available_until_ms:Date.now()-1},language),
      liveOverview({...prediction,stage:"STALE"},language)]) {
    assert.doesNotMatch(html,/Balance details|余额明细|0\.01 pUSD|0\.1 pUSD|<dd>0\.1<\/dd>|<dd>20<\/dd>/);
  }
}
assert.doesNotMatch(liveOverview({...prediction,account_cash:{...cash,asset:"USDT"}}),/Balance details/);
assert.doesNotMatch(liveOverview({...prediction,account_available:"0"}),/Balance details/);
console.log("PASS bilingual balance details, external principal, fee cap, matching cash and expiry");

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
const activeGrant = {...view.grant,grant_id:"g",grant_generation:"3"};
const traded = {...activeGrant,committed:"850"};
assert.ok(renewalAllowsRevision(activeGrant,traded));
assert.ok(!renewalAllowsRevision(activeGrant,{...traded,grant_generation:"4"}));
assert.ok(!renewalAllowsRevision(activeGrant,{...traded,grant_generation:undefined}));
for (const [operation,label,impact,success,cn] of [
  ["UNCHANGED","Confirm no changes",/sends no command/,/No command sent/,/不会发送命令/],
  ["EXTEND_GRANT","Confirm extension",/Individual deadlines and STOP remain unchanged/,/still active/,/不关闭合同/],
  [undefined,"Confirm replacement",/closes existing contracts/,/Replacement recorded/,/关闭原合同/],
]) {
  const changes = operation ? {operation} : {};
  const review = {action:"renew",changes,warnings:[],expires_at_ms:oldEnd};
  const text = renewalText(review,false);
  assert.equal(text.label,label);
  assert.match(text.success,success);
  const markup = zh => renderToStaticMarkup(createElement(FundingFormReview,{zh,review}));
  assert.match(markup(false),impact);
  assert.match(markup(true),cn);
  if (operation === "EXTEND_GRANT") {
    assert.match(markup(false), /old deadline applies until the service confirms/);
    assert.match(markup(true), /服务确认新期限前/);
  }
  assert.doesNotMatch(markup(true),/EXTEND_GRANT|UNCHANGED/);
  assert.equal(renewalAllowsRevision(activeGrant,traded,review),!!operation);
  assert.equal(renewalAllowsRevision(activeGrant,{...traded,expired:true},review),false);
  assert.equal(renewalAllowsRevision(activeGrant,{...traded,expires_at_ms:oldEnd+1},review),false);
  assert.equal(renewalAllowsRevision(activeGrant,traded,{...review,action:"allocate"}),false);
}
console.log("PASS unchanged, in-place extension and replacement review and financial revision guards");
view.grant.expired = true;
assert.throws(()=>request("renew",{amount:"1200",deadline:localTime(oldEnd)}));
view.grant.shared_budget = false;
assert.match(render("renew"),/name="group0"/);
const renewalWithGroup = request("renew",{amount:"900",group0:"820",deadline:localTime(oldEnd+1000)});
assert.deepEqual(renewalWithGroup.task_limits,{desktop:"820"});
assert.equal(renewalWithGroup.max_principal,"900");
console.log("PASS owner scope, combined budget and deadline review, earlier future expiry, independent group limits");

{
  const lot = {asset:"BTC",instrument:"BTCUSDT",available:"0.06",financial_revision:"11"};
  const book = {...source,allowed_actions:["exit_position"],blocked_reasons:[],exit_position:lot};
  const revoked = {...desk,revision:"11",grant:{revoked:true},books:[book],allowed_actions:[]};
  const context = {t,action:"exit_position",book,view:revoked};
  const input = fundingInput({quantity:"0.02000000"},context);
  assert.deepEqual(input,{action:"exit_position",allocation_id:"book-A",asset:"BTC",instrument:"BTCUSDT",
    quantity:"0.02",financial_revision:"11"});
  assert.equal(fundingInput({quantity:lot.available},context).quantity,"0.06");
  for (const quantity of ["0","-1","0.06000001","0.000000001","1e-2"]) {
    assert.throws(()=>fundingInput({quantity},context));
  }
  for (const patch of [{allowed_actions:[]},{exit_position:undefined},{exit_position:{...lot,asset:""}},
      {exit_position:{...lot,financial_revision:"10"}},{exit_position:{...lot,available:"0"}}])
    assert.equal(positionExit(revoked,{...book,...patch}),undefined);
  for (const patch of [{environment:"paper"},{stage:"STALE"},{grant:{revoked:false}}])
    assert.equal(positionExit({...revoked,...patch},book),undefined);
  const form = render("exit_position",context);
  assert.match(form,/BTCUSDT.*0\.06 BTC.*name="quantity"/);
  assert.doesNotMatch(form,/name="(amount|destination|asset)"|USDT<\/label>/);
  const changes = {strategy_id:"A",allocation_id:"book-A",asset:"BTC",instrument:"BTCUSDT",quantity:"0.02",
    available_before:"0.06",available_after:"0.04",desk_before:"0.04",desk_after:"0.06",financial_revision:"11"};
  const review = {action:"exit_position",changes,warnings:[],expires_at_ms:Date.now()+60000};
  assert.ok(matchesPositionReview(input,book,review));
  for (const mismatch of [{quantity:"0.03"},{desk_after:"0.05999999"},{available_after:"0.06"},{asset:"USDT"},
      {strategy_id:"B"},{allocation_id:"book-B"},{financial_revision:"12"}])
    assert.equal(matchesPositionReview(input,book,{...review,changes:{...changes,...mismatch}}),false);
  for (const zh of [true,false]) {
    const preview = renderToStaticMarkup(createElement(FundingFormReview,{review,zh}));
    assert.match(preview,zh?/授权保持撤销/:/grant stays revoked/);
    assert.match(preview,/0\.02 BTC.*0\.06 → <b>0\.04 BTC.*0\.04 → <b>0\.06 BTC/);
    assert.doesNotMatch(preview,/手续费|Fee|0\.02 USDT/);
  }
  console.log("PASS revoked Spot lot quantity, eligibility, exact split and reviewed Manual credit");
}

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
