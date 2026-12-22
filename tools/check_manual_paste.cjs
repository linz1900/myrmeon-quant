// Pure paste parsing. No renderer, account access, IPC or trading process.
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const root = path.join(__dirname, '..');
const ts = require(path.join(root, 'desktop/node_modules/typescript'));
const source = fs.readFileSync(path.join(root, 'desktop/src/pages/lane/ManualLive.tsx'), 'utf8');
const output = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX } }).outputText;
const api = {};
new Function('require', 'exports', output)(() => ({}), api);
const raw = { kind: 'SINGLE_EXECUTION', execution_id: 'sample', order: { price: '0.5', total_pusd: '1' }, capital: '10' };
assert.deepEqual(api.extract(JSON.stringify(raw)), raw);
assert.deepEqual(api.extract(JSON.stringify({ intent: raw })), raw);
const strategy = { manifest: { strategy_id: 'synthetic' }, program: { rules: [] } };
assert.deepEqual(api.extract(JSON.stringify({ request: strategy })).strategy, strategy);
const wrapped = { schema: 'myrmeon-manual-contract/1', strategy, execution: { venue: 'example' }, limits: {}, validity: {} };
assert.deepEqual(api.extract(JSON.stringify(wrapped)), wrapped);
assert.throws(() => api.extract('[]'));
assert.throws(() => api.extract('{"kind":"STOP","strategy":{}}'));
assert.throws(() => api.extract('{"schema":"myrmeon-manual-contract/999"}'));
assert.throws(() => api.extract('print("execute")'));
assert.throws(() => api.extract('{"comment":"no strategy"}'));
assert.throws(() => api.extract(JSON.stringify({...wrapped,execution:{apiKey:"synthetic"}})), /Credentials/);
assert.throws(() => api.extract(JSON.stringify({...strategy, extra:[{private_key:"synthetic"}]})), /Credentials/);
for (const product of ["spot","perp"]) {
  const example = JSON.parse(fs.readFileSync(path.join(root, "examples/manual-live/binance-" + product + "-exit.synthetic.json"), "utf8"));
  assert.deepEqual(api.complete(api.extract(JSON.stringify(example)), {}), example);
  const bare = api.extract(JSON.stringify({request:example.strategy, wind_down:example.wind_down}));
  assert.throws(() => api.complete(bare, {}), /base/);
  const fields = {...example.execution,...example.limits,...example.validity};
  const inputs = Object.fromEntries(Object.entries(fields).map(([k,v]) => [k,String(v)]));
  const intent = api.complete(bare, inputs);
  const {fee_upper_bps, ...automatic} = inputs;
  assert(!Object.hasOwn(api.complete(bare, automatic), 'fee_upper_bps'));
  assert.equal(intent.fee_upper_bps, Number(fee_upper_bps));
  if (product === 'spot') {
    assert.equal(intent.reinvest_bps, undefined);
    assert.equal(intent.capital, undefined);
    for (const old of [{reinvest_bps:0}, {capital:'100'}]) {
      const drafted = {...example, limits:{...example.limits, ...old}};
      assert.throws(()=>api.complete(api.extract(JSON.stringify(drafted)), {}));
    }
  } else {
    assert.equal(intent.capital, example.limits.capital);
  }
  const {inventory, ...binding} = example.execution;
  assert.deepEqual(intent.execution, binding);
  assert.deepEqual(intent.wind_down, example.wind_down);
  assert.equal(intent.max_position_notional, example.limits.max_position_notional);
}
console.log('Manual contract parsing checks passed, including Spot and USD-M. No account or execution calls.');
const common={capital:'50',max_order:'12',fee_upper_bps:'10',price:'1',expires_at:'2031-01-01T01:00:00Z',side:'BUY',tif:'IOC'};
const spot={...common,product:'SPOT',base:'aaa',quote:'bbb',quantity:'3',max_position_notional:'40'};
assert.equal(api.orderDraft(spot,'fixture').execution.instrument,'AAABBB');
assert.equal(api.orderDraft({...spot,side:'SELL',cost:'2'},'fixture').execution.inventory.cost,'2');
assert.equal(api.orderDraft({...spot,side:'SELL'},'fixture').execution.inventory,undefined);
for (const fee_upper_bps of ["", "   ", undefined]) {
  assert(!Object.hasOwn(api.orderDraft({...spot,fee_upper_bps},'fixture').limits,'fee_upper_bps'));
  assert.throws(()=>api.orderDraft({...spot,fee_upper_bps},'fixture',false,true));
}
assert.equal(api.orderDraft({...spot,fee_upper_bps:'0'},'fixture').limits.fee_upper_bps,0);
assert.throws(()=>api.orderDraft({...spot,fee_upper_bps:'1.5'},'fixture'));
assert(!Object.hasOwn(api.orderDraft({...spot,product:'PERP',initial_margin_bps:'2000',
  maintenance_margin_bps:'500',fee_upper_bps:''},'fixture').limits,'fee_upper_bps'));
assert.equal(api.orderDraft({...spot,product:'PERP',initial_margin_bps:'2000',maintenance_margin_bps:'500'},'fixture').execution.initial_margin_bps,2000);
const sentinel='999999999999999999.99999999';
const marketBuy={...spot,base:'ETH',quote:'USDT',tif:'MARKET',quantity:'0.02',capital:sentinel,max_order:sentinel};
for (const payment_cap of ['', '0', '0.00000000', '-1', '1e2', '0.000000001', sentinel]) {
  assert.throws(()=>api.orderDraft({...marketBuy,payment_cap},'fixture'));
}
const capped=api.orderDraft({...marketBuy,payment_cap:'50'},'fixture');
assert.equal(capped.limits.max_order,'50');
assert.equal(capped.single_execution.order.quantity,'0.02');
assert.equal(capped.limits.capital,sentinel);
assert.equal(api.orderDraft({...marketBuy,side:'SELL'},'fixture').limits.max_order,sentinel);
const prediction=JSON.parse(fs.readFileSync(path.join(root,'examples/manual-live/polymarket-single.synthetic.json')));
const pm={...common,product:'PREDICTION_CLAIM',market:JSON.stringify(prediction.execution.market),asset_id:'512',tick_size:'0.01',price:'0.50',tif:'FAK',total_pusd:prediction.single_execution.order.total_pusd};
assert.throws(()=>api.orderDraft({...pm,fee_upper_bps:''},'fixture'));
const order=api.orderDraft(pm,'fixture');
assert.deepEqual(order.execution,prediction.execution);
assert.deepEqual(order.single_execution.order,prediction.single_execution.order);
assert.throws(()=>api.orderDraft({...pm,asset_id:'missing'},'fixture'));
console.log('Spot / USD-M / prediction tickets and missing input rejection passed.');

// Exercise the actual component event handlers with a memory-only bridge.
// The test owns the hook slots and never imports Tauri or an account API.
async function ticketFlow() {
  const slots=[], calls=[];
  let index=0;
  const hooks={useLayoutEffect(){},useEffect(){},useQueryClient(){return {invalidateQueries(){},prefetchInfiniteQuery(){}}},
    useState(initial) {
      const i=index++;
      if(i>=slots.length) slots.push(typeof initial==='function'?initial():initial);
      return [slots[i], value=>{slots[i]=typeof value==='function'?value(slots[i]):value}];
    },
    useRef(value) {return hooks.useState({current:value})[0]}
  };
  const bridge={
    async manualLiveReview(intent){calls.push('review');assert.equal(intent.schema,wrapped.schema);return {id:'one',review_sha256:'fixture',summary:'synthetic'}},
    async manualLiveConfirm(id,digest){calls.push('confirm');assert.deepEqual([id,digest],['one','fixture']);throw Error('unknown response')},
    async importStrategyFile(language,digest){calls.push('stage');assert.equal(language,'RUST_PROCESS');return {imported:true,digest}}
  };
  const ui={}, jsx=(type,props)=>({type,props});
  new Function('require','exports','crypto',output)(name=>(name==='react'||name==='@tanstack/react-query')?hooks:name==='react/jsx-runtime'?{jsx,jsxs:jsx}:name==='../../api'?bridge:{orderReviewError:String,activityOptions:()=>({}),useEconomicRefresh:()=>()=>{},accountStatusLabel:()=>"ready",accountStatusTone:()=>"ok",usePersonalAccounts:()=>({data:{accounts:[{account_id:"synthetic",environment:"LIVE",allowed_actions:[]}]}}),usePersonalAccountSelection:()=>['synthetic',()=>{}]},ui,require('node:crypto'));
  function render(language='zh'){
    index=0;
    const elements=[];
    function walk(item){
      if(Array.isArray(item)) return item.forEach(walk);
      if(item?.props){elements.push(item);walk(item.props.children)}
    }
    const page=ui.ManualLive({language});
    walk(page.type(page.props));
    return elements;
  }
  const button=(label,lang)=>render(lang).find(e=>e.type==='button' && String(e.props.children).startsWith(label));
  assert(button('Review order','en'));
  await button('检查订单').props.onClick();
  assert.deepEqual(calls,[]);
  button('导入合同').props.onClick();
  const contract={...wrapped,strategy:{program:{rules:[{action:{kind:'CUSTOM_STRATEGY',language:'RUST_PROCESS',source_sha256:'a'.repeat(64)}}]}}};
  render().find(x=>x.type==='textarea').props.onChange({target:{value:JSON.stringify(contract)}});
  await button('选择策略文件').props.onClick();
  assert.deepEqual(calls,['stage']);
  await button('检查合同').props.onClick();
  assert.deepEqual(calls,['stage','review']);
  const confirm=button('确认并提交').props.onClick;
  await Promise.all([confirm(),confirm()]);
  assert.deepEqual(calls,['stage','review','confirm']);
  assert(button('核查合同状态'));
  assert(!button('确认并提交'));
  console.log('Desktop staged import, explicit review, double click and unknown receipt passed.');

  button('新建草稿').props.onClick();
  // An activation preview can never draw principal, even on a second click.
  const actions=[];
  bridge.manualLiveReview=async intent=>{
    assert.deepEqual(intent,wrapped);
    actions.push('read');
    return {id:'start',desk_activation:true,review_sha256:'start-review',summary:'A'};
  };
  bridge.manualLiveConfirm=async (id,digest)=>{
    assert.equal(digest,id+'-review');
    actions.push(id);
    return {status:'CONTRACT_COMMITTED'};
  };
  render().find(x=>x.type==='textarea').props.onChange({target:{value:JSON.stringify(wrapped)}});
  await button('检查合同').props.onClick();
  assert(!button('确认分配本金'));
  const activate=button('确认启动实盘策略').props.onClick;
  await Promise.all([activate(),activate()]);
  assert.deepEqual(actions,['read','start']);
  button('新建草稿').props.onClick();
  console.log('Cash activation only, no funding action or duplicate confirmation.');
  button('普通下单').props.onClick();
  let ticket;
  bridge.manualLiveReview=async intent=>{
    calls.push('ticket-review');
    ticket=intent;
    return {id:'two',review_sha256:'ticket',summary:'synthetic ticket'};
  };
  bridge.manualLiveConfirm=async (id,digest)=>{
    calls.push('ticket-confirm');
    assert.deepEqual([id,digest],['two','ticket']);
    return {status:'ACCEPTED',execution_id:'synthetic-only'};
  };
  const change=(label,value)=>{
    const field=render('en').find(x=>x.type==='label' && x.props.children[0]===label);
    assert(field,label);
    field.props.children[1].props.onChange({target:{value}});
  };
  for(const [label,value] of Object.entries({'Base asset':spot.base,'Quote asset':spot.quote,
      Quantity:spot.quantity,'Limit price':spot.price,'Ticket budget':spot.capital,'Ticket cap':spot.max_order,
      'Position cap':spot.max_position_notional,'Fee cap (bps, optional)':spot.fee_upper_bps})) change(label,value);
  await button('Review order','en').props.onClick();
  assert.equal(ticket.execution.instrument,'AAABBB');
  assert(!ticket.single_execution.wait_policy && Date.parse(ticket.validity.expires_at)>Date.now());
  assert.equal(ticket.limits.fee_upper_bps,10);
  button('Edit','en').props.onClick();
  assert(!button('Confirm and submit','en'));
  change('Fee cap (bps, optional)','11');
  await button('Review order','en').props.onClick();
  assert.equal(ticket.limits.fee_upper_bps,11);
  await button('Confirm and submit','en').props.onClick();
  assert.deepEqual(calls.slice(3),['ticket-review','ticket-review','ticket-confirm']);
  assert(render('en').some(x=>x.props.role==='status' && x.props.children==='ACCEPTED · synthetic-only'));
  console.log('Ticket editing, re-review, fee propagation and successful receipt passed.');
}
ticketFlow().catch(e=>{console.error(e);process.exitCode=1});
