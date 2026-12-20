import { useEconomicRefresh } from "../../refresh";
import { AccountActivity, activityOptions } from "./OrderActivity";
import { FundingPage } from "./FundingPage";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { ticketMarket, listProposals, readProposal, archiveProposal } from "../../api";
import { TradingRecords } from "./TradingRecords";
import { importStrategyFile, manualLiveReview, manualLiveConfirm, operatorContract, type ManualLiveReview } from "../../api";
import type { Language } from "../../i18n";
import { accountStatusLabel, accountStatusTone, faultMessage, missingEvidenceLabel, usePersonalAccountSelection, usePersonalAccounts } from "../../personalAccounts";
import { ContractManagement, type OperationDraft } from "./ContractManagement";
import type { ManualLivePage } from "../../workbenchRoute";

// Parsing pasted data never contacts an account or starts a service.
const fields = ["market", "asset_id", "outcome", "tick_size", "fee_upper_bps", "capital", "max_order", "expires_at"] as const;
type Contract = Record<string, unknown>;
const binanceFields = ["base", "quote", "capital", "max_order", "max_position_notional", "fee_upper_bps", "expires_at"];
const margins = ["initial_margin_bps", "maintenance_margin_bps"];
function inputFields(doc: Contract) {
  const execution = doc.execution as Contract | undefined;
  return execution?.venue === "binance"
    ? [...binanceFields, ...(execution.product === "PERP" ? margins : [])]
    : fields;
}

export function complete(doc: Contract, extra: Record<string, string>): Contract {
  if (doc.schema) return doc;
  const result = { ...doc };
  const execution = doc.execution as Contract | undefined;
  const binance = execution?.venue === "binance";
  const binding = { ...execution };
  for (const key of inputFields(doc)) {
    const target = binance && (key === "base" || key === "quote" || margins.includes(key)) ? binding : result;
    if (target[key] !== undefined) continue;
    const value = extra[key]?.trim();
    if (!value) throw new Error("Required · " + key);
    if (key.endsWith("_bps") && !/^\d{1,5}$/.test(value)) throw new Error("Invalid bps · " + key);
    target[key] = key === "market" ? JSON.parse(value) : key.endsWith("_bps") ? Number(value) : value;
  }
  if (binance) result.execution = binding;
  return result;
}
export function extract(text: string): Contract {
  const reserved = new Set(["privatekey", "apikey", "apisecret", "secret", "secretkey", "passphrase",
    "credential", "credentials", "accesstoken", "signingkey", "password", "mnemonic", "seedphrase",
    "clobcredentials", "apipassphrase"]);
  const value: unknown = JSON.parse(text, (key, item) => {
    if (reserved.has(key.toLowerCase().replace(/[^a-z0-9]/g, ""))) throw new Error("Credentials do not belong in a contract");
    return item;
  });
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Expected contract JSON");
  const doc = value as Contract;
  if (doc.schema === "myrmeon-manual-contract/1") {
    // Preserve the envelope for the authoritative adapter. It validates the
    // venue and account as well as the financial fields after local parsing.
    return doc;
  }
  if (typeof doc.schema === "string" && doc.schema.startsWith("myrmeon-manual-contract/")) throw new Error("Unsupported manual contract version");
  const source = doc.intent && typeof doc.intent === "object" ? doc.intent as Contract : doc;
  if (source.kind !== undefined) {
    if (source.kind !== "SINGLE_EXECUTION" && source.kind !== "CONTINUOUS") throw new Error("Unsupported contract kind");
    return source;
  }
  const request = doc.request ?? (doc.manifest && doc.program ? doc : undefined);
  const result: Contract = {};
  for (const name of fields) if (source[name] !== undefined) result[name] = source[name];
  if (source.kind === "SINGLE_EXECUTION") {
    result.kind = source.kind; result.order = source.order; result.execution_id = source.execution_id;
  } else {
    result.kind = "CONTINUOUS"; result.strategy = source.strategy ?? request;
  }
  if (!result.kind || (result.kind === "CONTINUOUS" && !result.strategy)) throw new Error("Missing strategy manifest and program");
  const scope = (result.strategy as Contract)?.execution_scope as Contract | undefined;
  if (scope?.venue === "binance") {
    if (!["SPOT","PERP"].includes(String(scope.product)) || !scope.instrument) throw new Error("Unsupported Binance execution scope");
    result.execution = { venue: scope.venue, product: scope.product, instrument: scope.instrument };
    if (source.max_position_notional !== undefined) result.max_position_notional = source.max_position_notional;
  }
  if (source.wind_down !== undefined) result.wind_down = source.wind_down;
  return result;
}

type Values = Record<string, string>;
const labels: Record<string, [string,string]> = {
  base:["基础资产","Base asset"], quote:["计价资产","Quote asset"], price:["限价","Limit price"],
  quantity:["数量","Quantity"],cost:["分配库存的总成本","Assigned cost basis"],
  payment_cap:["本单最高支付金额（不含手续费）","Payment cap excluding fees"],
  capital:["本次预算","Ticket budget"], max_order:["本单上限","Ticket cap"],
  max_position_notional:["持仓金额上限","Position cap"], fee_upper_bps:["费率上限 (bps)","Fee cap (bps)"],
  initial_margin_bps:["初始保证金 (bps)","Initial margin (bps)"], maintenance_margin_bps:["维持保证金 (bps)","Maintenance margin (bps)"],
  expires_at:["授权截止（本地时间）","Expiry (local time)"], market:["市场元数据 JSON","Market metadata JSON"],
  asset_id:["结果代币 ID","Outcome token ID"], outcome:["结果方向","Outcome"], tick_size:["最小价格步长","Price tick"],
  min_order_notional:["本机最低金额","Local minimum"],max_open_orders:["活动单上限","Open order limit"],
  max_in_flight_notional:["在途金额上限","In-flight cap"],price_band_bps:["价格带（bps，留空默认关闭）","Price band (bps, off by default)"],
  total_pusd:["含费预算 (pUSD)","All-in budget (pUSD)"],
};

function choices(market: Contract) {
  const list = (v:unknown):string[] => {
    const value = typeof v === "string" ? JSON.parse(v) : v;
    if (!Array.isArray(value) || value.some(x=>typeof x!=="string" || !x)) throw Error("Invalid market metadata");
    return value;
  };
  const ids = list(market.positionIds ?? market.clobTokenIds);
  const names = list(market.outcomes);
  if (!ids.length || names.length!==ids.length || new Set(ids).size!==ids.length) throw Error("Ambiguous market");
  return ids.map((id,i)=>({id,name:names[i]}));
}

const unbounded="999999999999999999.99999999";
function needsPaymentCap(v:Values) {
  return v.product==="SPOT" && v.side==="BUY" && v.tif==="MARKET";
}

export function orderDraft(v:Values, id:string, zh=true):Contract {
  const get = (key:string) => {
    const value=v[key]?.trim();
    if (!value) throw Error((zh?"请填写 ":"Required · ")+(labels[key]?.[zh?0:1] ?? key));
    return value;
  };
  const bps=(key:string)=>{
    const value=get(key);
    if (!/^\d{1,5}$/.test(value)||Number(value)>10000) throw Error(labels[key][zh?0:1]);
    return Number(value);
  };
  const product=get("product"), pm=product==="PREDICTION_CLAIM";
  const execution: Contract={product,venue:pm?"polymarket":"binance"};
  const cap=needsPaymentCap(v)?get("payment_cap"):get("max_order");
  if(needsPaymentCap(v) && (!/^(0|[1-9][0-9]{0,17})(\.[0-9]{1,8})?$/.test(cap)
      || !/[1-9]/.test(cap) || cap===unbounded)) {
    throw Error(zh?"请填写本单最高支付金额，最多 8 位小数":"Enter a positive payment cap with up to 8 decimal places");
  }
  const limits:Contract={capital:get("capital"),max_order:cap,fee_upper_bps:bps("fee_upper_bps")};
  const settings:Contract={};
  for(const k of ["min_order_notional","max_open_orders","max_in_flight_notional","price_band_bps"]){
    if(v[k]?.trim()) settings[k]=k==="max_open_orders"||k==="price_band_bps"?bps(k):get(k);
  }
  if(Object.keys(settings).length) limits.ticket_settings=settings;
  const order:Contract=!pm && v.tif==="MARKET"?{}:{price:get("price")};
  if (pm) {
    const market=extractMarket(get("market"));
    const selected=choices(market).find(item=>item.id===v.asset_id);
    if (!selected) throw Error(zh?"请选择市场结果":"Choose an outcome");
    Object.assign(execution,{market,asset_id:selected.id,outcome:selected.name,tick_size:get("tick_size")});
    const side=v.side||"BUY", size=side==="BUY" && v.tif!=="GTC"?"total_pusd":"quantity";
    Object.assign(order,{side,order_type:get("tif"),[size]:get(size)});
  } else {
    const base=get("base").toUpperCase(),quote=get("quote").toUpperCase();
    if(base===quote || ![base,quote].every(asset=>/^[A-Z0-9]{1,20}$/.test(asset)))
      throw Error(zh?"请填写不同的基础资产和计价资产代码":"Enter distinct base and quote asset codes");
    Object.assign(execution,{base,quote,instrument:base+quote});
    limits.max_position_notional=get("max_position_notional");
    if (product==="PERP") Object.assign(execution,{initial_margin_bps:bps("initial_margin_bps"),maintenance_margin_bps:bps("maintenance_margin_bps")});
    else if (v.side==="SELL" && v.cost?.trim()) execution.inventory={qty:get("quantity"),cost:get("cost")};
    if (product==="PERP" && v.reduce_only==="yes") order.reduce_only=true;
    if (v.tif==="MARKET") Object.assign(order,{side:get("side"),order_type:"MARKET",quantity:get("quantity")});
    else Object.assign(order,{side:get("side"),order_type:"LIMIT",time_in_force:get("tif"),quantity:get("quantity")});
  }
  const expires_at=new Date(get("expires_at")).toISOString().replace(".000Z","Z");
  return {schema:"myrmeon-manual-contract/1",execution,limits,validity:{expires_at},single_execution:{id,order,...(v.tif==="GTC" && v.wait==="yes"?{wait_policy:"UNTIL_DEADLINE"}:{})}};
}
function extractMarket(raw:string):Contract {
  const market=JSON.parse(raw);
  if (!market || Array.isArray(market) || typeof market!=="object") throw Error("Market JSON");
  return market;
}

function suggestedExpiry():string {
  const until=new Date(Date.now()+24*60*60*1000);
  const local=until.getTime()-until.getTimezoneOffset()*60000;
  return new Date(local).toISOString().slice(0,16);
}

function ProposalInbox({zh,load}:{zh:boolean;load:(text:string,source:string)=>void}) {
  const [rows,setRows]=useState<{id:string;received:number}[]>([]);
  const [error,setError]=useState("");
  const [busy,setBusy]=useState(true);
  const t=(a:string,b:string)=>zh?a:b;
  async function refresh(){
    setBusy(true);setError("");
    try {setRows(await listProposals());} catch(e){setError(String(e));} finally{setBusy(false);}
  }
  useEffect(()=>{void refresh();},[]);
  async function open(id:string,archive:boolean){
    setBusy(true);setError("");
    try {
      if(archive){await archiveProposal(id);await refresh();return;}
      const draft=await readProposal(id);
      load(JSON.stringify(draft.contract,null,2),draft.principal+" · "+id.slice(0,12));
    }catch(e){setError(String(e));}finally{setBusy(false);}
  }
  return <section className="panel proposal-inbox">
    <div><h2>{t("待确认提案","Pending proposals")}</h2><button disabled={busy} onClick={refresh}>{t("刷新","Refresh")}</button></div>
    <p>{t("打开提案后，你可以先核对草稿，确认后才会提交。已提交的合同可在“我的合同”中管理。归档只会从列表中移除草稿，不影响已提交的合同。","Open a proposal to review the draft. Nothing is submitted until you confirm. You can manage submitted contracts under My contracts. Archiving a draft removes it from this list without affecting any submitted contracts.")}</p>
    {error?<p role="alert">{error}</p>:busy?<p role="status">{t("读取中…","Loading…")}</p>:!rows.length&&<p>{t("暂无提案","No pending proposals")}</p>}
    {rows.map(row=><div key={row.id}>
      <code title={row.id}>{row.id.slice(0,12)}</code><time>{new Date(row.received*1000).toLocaleString()}</time>
      <button disabled={busy} onClick={()=>open(row.id,false)}>{t("打开草稿","Open draft")}</button>
      <button className="ghost" disabled={busy} onClick={()=>open(row.id,true)}>{t("归档","Archive")}</button>
    </div>)}
  </section>;
}

function useTicketSelection(){
  const accountsQuery=usePersonalAccounts();
  const accountRows=accountsQuery.data?.accounts ?? [];
  const [accountId,chooseAccount]=usePersonalAccountSelection(accountsQuery.data?.accounts);
  const selectedAccount=accountRows.find(row=>row.account_id===accountId);
  const activeAccount=selectedAccount;
  const ticketDefaults=activeAccount?.ticket_defaults;
  return {accountsQuery,accountRows,accountId,chooseAccount,selectedAccount,activeAccount,ticketDefaults};
}

export function ManualLive({ language, initialPage, fundingTarget }: { language: Language; initialPage?: ManualLivePage; fundingTarget?: string }) {
  const [page,setPage]=useState<string>(initialPage??"order");
  const selection=useTicketSelection();
  const {activeAccount:a,ticketDefaults:d}=selection;
  const account=JSON.stringify([a?.account_id,a?.environment,a?.venue,a?.product,a?.credential_revision]);
  // A changed binding or limit invalidates the draft and any outstanding review.
  // A temporary sync pause only disables review of the unchanged candidate.
  const market=d?JSON.stringify([d.venue,d.product,d.instrument,d.base,d.quote,d.spot_pair_scope??d.spot_pair_review,
    d.capital,d.max_order,d.max_position_notional,d.max_account_position_notional,d.fee_upper_bps,
    d.min_order_notional,d.max_in_flight_notional,d.max_open_orders,d.price_band_bps,
    d.initial_margin_bps,d.maintenance_margin_bps,d.sources,d.claims.map(c=>[c.market.id,c.asset_id])]):null;
  // A first binding appears while activating a new account. Keep that ticket
  // for its separate order review. Replacing a binding always starts fresh.
  const [previous,setPrevious]=useState({account,market,revision:0});
  const activation=useRef<string|null>(null);
  const ownActivation=previous.market===null && market!==null && activation.current===account;
  const replaced=account!==previous.account || (market!==previous.market && !ownActivation);
  useLayoutEffect(()=>{activation.current=null;},[account,market]);
  const revision=previous.revision+Number(replaced);
  if(account!==previous.account || market!==previous.market)setPrevious({account,market,revision});
  const receipts=useRef(new Map<string,string>());
  return <ScopedManualLive key={revision} {...{language,page,setPage,fundingTarget,selection,account,market,activation,receipts:receipts.current}}/>;
}

function ScopedManualLive({language,page,setPage,fundingTarget,selection,account,market,activation,receipts}:{
  language:Language;fundingTarget?:string;page:string;setPage:(page:string)=>void;selection:ReturnType<typeof useTicketSelection>;
  account:string;market:string|null;activation:{current:string|null};receipts:Map<string,string>;
}){
  const zh=language==="zh";
  const t=(a:string,b:string)=>zh?a:b;
  const [text,setText]=useState("");
  const [source,setSource]=useState("");
  const [change,setChange]=useState<OperationDraft>();
  const [extra,setExtra]=useState<Values>({});
  const [form,setForm]=useState<Values>({product:"SPOT",side:"BUY",tif:"GTC"});
  const [review,setReview]=useState<ManualLiveReview>();
  const [message,setMessage]=useState("");
  const [busy,setBusy]=useState(false);
  const [attempted,setAttempted]=useState(false);
  const [confirmedTicket,setConfirmedTicket]=useState(false);
  const submitting=useRef<string>("");
  const [staged,setStaged]=useState("");
  const [orderId,setOrderId]=useState(()=>crypto.randomUUID());
  const queryClient=useQueryClient();
  const refreshEconomic=useEconomicRefresh();
  const {accountsQuery,accountRows,accountId,chooseAccount,selectedAccount,activeAccount,ticketDefaults}=selection;
  const mounted=useRef(true);
  useLayoutEffect(()=>{
    mounted.current=true;
    return ()=>{mounted.current=false;};
  },[]);
  const boundPolicy=!!(ticketDefaults?.capital && ticketDefaults.max_order && ticketDefaults.fee_upper_bps!=null
    && (ticketDefaults.venue!=="binance" || (ticketDefaults.max_position_notional
      && (ticketDefaults.product!=="PERP" || (ticketDefaults.initial_margin_bps!=null && ticketDefaults.maintenance_margin_bps!=null)))));
  const spotReview=boundPolicy && ticketDefaults?.spot_pair_review===true
    && activeAccount?.service_status==="available" && activeAccount.environment==="LIVE"
    && ticketDefaults.venue==="binance" && ticketDefaults.product==="SPOT";
  const appliedDefaults=useRef<string|null>(null);
  const [recovering,setRecovering]=useState(false);
  const [recoveryNotice,setRecoveryNotice]=useState("");
  const ticket=page==="order", pm=form.product==="PREDICTION_CLAIM";
  let parsed:Contract|undefined, parseError="";
  if (!ticket && text.trim()) {try {parsed=extract(text);} catch(e){parseError=String(e);}}
  const binding=parsed?.execution as Contract|undefined;
  const missing=parsed && !parsed.schema ? inputFields(parsed).filter(k=>
    (binding?.venue==="binance" && (k==="base" || k==="quote" || margins.includes(k))?binding[k]:parsed![k])===undefined):[];
  const strategy=parsed?.strategy as Contract|undefined;
  const request=(strategy?.request ?? strategy) as {program?:{rules?:{action?:Contract}[]};manifest?:Contract}|undefined;
  const first=request?.program?.rules?.[0]?.action;
  const kind=first?.kind==="CUSTOM_STRATEGY"?String(first.language):"Calculation Graph";
  const digest=String(first?.source_sha256??"");
  const external=kind==="PYTHON"||kind==="RUST_PROCESS";
  const incompleteSpot=ticket && ticketDefaults?.venue==="binance" && ticketDefaults.product==="SPOT" &&
    (!boundPolicy || !ticketDefaults.base || !ticketDefaults.quote ||
      ticketDefaults.instrument!==ticketDefaults.base+ticketDefaults.quote);
  const candidatePaused=ticket && ticketDefaults?.spot_pair_scope && !spotReview &&
    !!form.base && form.base.trim().toUpperCase()!==ticketDefaults.base;
  const disabled=busy||attempted||!!review||incompleteSpot;
  function clear(){setReview(undefined);setMessage("");}
  function chooseProduct(product:string){
    const venue=product==="PREDICTION_CLAIM"?"polymarket":"binance";
    const nativeProduct=product==="PREDICTION_CLAIM"?"PREDICTION_CLAIM":product;
    if(selectedAccount?.venue!==venue || selectedAccount.product!==nativeProduct){
      chooseAccount(null);
    }
  }
  function draftWithDefaults(v:Values):Values{
    const d=activeAccount?.ticket_defaults;
    if(!d || !activeAccount || !boundPolicy)return v;
    const next:Values={...v,product:d.product,side:v.side??"BUY",
      capital:d.capital??"",max_order:d.max_order??"",fee_upper_bps:d.fee_upper_bps==null?"":String(d.fee_upper_bps),
      max_position_notional:d.max_position_notional??"",expires_at:v.expires_at||suggestedExpiry()};
    if(d.base)next.base=d.base;
    if(d.quote)next.quote=d.quote;
    if(d.product==="PERP"){
      if(d.initial_margin_bps!=null)next.initial_margin_bps=String(d.initial_margin_bps);
      if(d.maintenance_margin_bps!=null)next.maintenance_margin_bps=String(d.maintenance_margin_bps);
    }
    if(d.venue==="polymarket" && d.claims.length===1){
      const claim=d.claims[0];
      next.lookupId=String(claim.market.id??"");
      next.market=JSON.stringify(claim.market);
      next.asset_id=claim.asset_id;
      next.outcome=choices(claim.market).find(row=>row.id===claim.asset_id)?.name??"";
      next.tick_size=claim.tick_size;
      next.fee_upper_bps=String(claim.fee_upper_bps);
      next.quoteText="";
    }
    if(v.product!==d.product || !v.tif)next.tif="GTC";
    return next;
  }
  useEffect(()=>{
    const d=activeAccount?.ticket_defaults;
    if(!d || !activeAccount || !boundPolicy || appliedDefaults.current===activeAccount.account_id)return;
    appliedDefaults.current=activeAccount.account_id;
    setForm(v=>draftWithDefaults(v));
  },[activeAccount?.account_id,boundPolicy,ticketDefaults]);
  function newDraft(){
    clear();setAttempted(false);setConfirmedTicket(false);setOrderId(crypto.randomUUID());setText("");setExtra({});
    setForm(draftWithDefaults({product:"SPOT",side:"BUY",tif:"GTC",expires_at:suggestedExpiry()}));
    appliedDefaults.current=activeAccount && boundPolicy ? activeAccount.account_id : null;
  }
  async function recoverAccount(){
    const account=activeAccount?.account_id;
    if(!account||recovering)return;
    setRecovering(true);setRecoveryNotice("");
    try{
      await operatorContract({id:account,operation:"RESUME_OWNER"});
      setRecoveryNotice(t("已核对原账户状态。","Original account state checked."));
    }catch(e){setRecoveryNotice(faultMessage(e));}
    finally{void refreshEconomic();setRecovering(false);}
  }
  function update(key:string,value:string){
    clear();
    if (ticket && ["base","quote","market","asset_id","lookupId"].includes(key)) {
      setOrderId(crypto.randomUUID());
      if(key==="base"||key==="quote"){
        // Rebuild only from account policy. No prior price, inventory, risk
        // overrides, margin terms or consent follow the new market.
        setForm(v=>({...draftWithDefaults({product:v.product,base:v.base,quote:v.quote,
          side:"BUY",tif:"GTC",expires_at:suggestedExpiry()}),[key]:value}));
        return;
      }
      setForm(v=>({...v,side:"BUY",tif:"GTC",quantity:"",price:"",cost:"",total_pusd:"",
        payment_cap:"",wait:"no",reduce_only:"no",expires_at:suggestedExpiry(),[key]:value,
        ...(key==="market"||key==="lookupId"?{asset_id:"",quoteText:"",tick_size:"",fee_upper_bps:"",
          ...(key==="lookupId"?{market:""}:{lookupId:""})}:{})}));
    } else if (ticket) setForm(v=>({...v,[key]:value,...(key==="wait"?{}:{wait:"no"}),...(["side","tif"].includes(key)?{payment_cap:""}:{})}));
    else setExtra(v=>({...v,[key]:value}));
  }
  function field(key:string){
    const value=(ticket?form:extra)[key]??"";
    return <label key={key} className={key==="market"||key==="expires_at"?"wide":""}>
      {labels[key]?.[zh?0:1]??key}
      {key==="market"?<textarea rows={3} value={value} onChange={e=>update(key,e.target.value)}/>:
      <input type={key==="expires_at"?"datetime-local":"text"} value={value} onChange={e=>update(key,e.target.value)} autoComplete="off"/>}
    </label>;
  }
  let outcomes:{name:string;id:string}[]=[];
  let question="";
  if (ticket&&pm&&form.market) {try{const m=extractMarket(form.market); outcomes=choices(m);question=String(m.question??m.slug??m.id??"");}catch{parseError=t("请提供包含结果名称与代币 ID 的完整市场 JSON","Market JSON needs outcome names and token IDs");}}
  async function lookup(id:string,token=""){
    setBusy(true);clear();setOrderId(crypto.randomUUID());
    setForm(v=>({...v,side:"BUY",tif:"GTC",wait:"no",cost:"",expires_at:suggestedExpiry(),asset_id:"",quoteText:"",tick_size:"",fee_upper_bps:boundPolicy?(v.fee_upper_bps??""):"",price:"",quantity:"",total_pusd:""}));
    try{
      const data=await ticketMarket(id.trim(),token);
      if(data.market.id!==id.trim()||token!==(data.asset_id??""))throw Error("Market mismatch");
      const market=JSON.stringify(data.market);
      choices(data.market);
      const claimed=ticketDefaults?.claims.filter(c=>String(c.market.id)===id.trim()&&(!token||c.asset_id===token))??[];
      const stored=claimed.length===1?claimed[0]:undefined;
      setForm(v=>({...v,market,lookupId:id.trim(),asset_id:token,
        tick_size:stored?.tick_size??data.tick_size??"",
        fee_upper_bps:stored?String(stored.fee_upper_bps):(data.fee_bps??""),price:"",quantity:"",total_pusd:"",
        quoteText:token?t("买一 ","Bid ")+(data.bids??"—")+t(" · 卖一 "," · Ask ")+(data.asks??"—")+" · "+new Date().toLocaleTimeString():""}));
    }catch(e){setMessage(String(e));}finally{setBusy(false);}
  }
  async function prepare(){
    setBusy(true);clear();
    try {
      const chosen=activeAccount?.account_id;
      if(!chosen)throw Error(accountRows.length
        ?t("请先在页面上方的「交易账户」中按别名选择账户。","Choose an account by alias in Trading account at the top of this page.")
        :t("尚未找到可选账户，请先核对账户列表。","No account available. Check the account list first."));
      if(activeAccount.environment!=="LIVE" && activeAccount.environment!=="LIVE_CONTROLLED")
        throw Error(t("此账户不属于实盘环境，请切换账户。","Choose a live account to review this order."));
      if(activeAccount?.service_status==="control_unavailable")throw Error(
        t("账户状态未确认，请先在上方点击「重试查询」。","Account status unconfirmed. Select Retry query above."));
      if (!ticket&&!parsed) throw Error(parseError||t("请先选择或粘贴合同","Select or paste a contract first"));
      const params={...extra};
      if (params.expires_at) params.expires_at=new Date(params.expires_at).toISOString().replace(".000Z","Z");
      const intent=ticket?orderDraft(form,orderId,zh):complete(parsed!,params);
      setReview(await manualLiveReview(intent,chosen,language));
    } catch(e){setMessage(String(e));} finally{setBusy(false);}
  }
  async function prepareMarket(approval:ManualLiveReview){
    setBusy(true);
    setMessage(t("正在准备行情，不会排队或提交订单。","Preparing market data. No order will be queued or submitted."));
    let outcome="";
    try {
      const reply=await manualLiveConfirm(approval.id,approval.review_sha256);
      const labels:Record<string,string>={
        MARKET_CHECKING:t("正在核验交易规则。","Market checks in progress."),
        MARKET_JOURNAL:t("市场登记正在等待日志确认。","Market registration awaits journal confirmation."),
        MARKET_SUBSCRIBED:t("已订阅行情，数据就绪情况将在订单审核时核验。","Subscribed. The order review will check market data readiness."),
        MARKET_PENDING:t("行情准备尚未完成。","Market preparation pending."),
      };
      if(reply.market_only!==true || !Object.hasOwn(labels,reply.status))throw Error("MARKET_RESULT_UNVERIFIED");
      outcome=[labels[reply.status],reply.request_id].filter(Boolean).join(" · ");
    } catch(e) {
      outcome=t("行情准备结果未确认。","Market preparation unconfirmed.")+" "+String(e);
    } finally {
      if(mounted.current){
        const fresh=crypto.randomUUID();
        setOrderId(fresh);
        if(ticket)setForm(v=>({...v,wait:"no"}));
        else if(parsed){
          const single=parsed.single_execution as Contract|undefined;
          if(single)setText(JSON.stringify({...parsed,single_execution:{...single,id:fresh}},null,2));
          else if(parsed.kind==="SINGLE_EXECUTION")setText(JSON.stringify({...parsed,execution_id:fresh},null,2));
        }
        setReview(undefined);
        setMessage(outcome+" "+t("未排队或提交订单。请核对草稿，重新检查订单并单独确认。",
          "No order queued or submitted. Check the draft, review the order again and confirm separately."));
        setBusy(false);
      }
    }
  }
  async function confirm(){
    if (!review||busy||attempted||submitting.current===review.id) return;
    submitting.current=review.id;
    if(review.market_only===true)return prepareMarket(review);
    receipts.set(account,review.id);
    setConfirmedTicket(false);
    setBusy(true);setAttempted(true);
    let economic=true;
    try {
      const reply=await manualLiveConfirm(review.id,review.review_sha256);
      if (reply.status==="PERSONAL_ACCOUNT_ENABLED") {
        if(receipts.get(account)===review.id)receipts.delete(account);
        if(!mounted.current)return;
        activation.current=account;
        // Enabling the account is not an order. Recompute the same ticket draft
        // against the now-enabled owner, so the user confirms one economic order
        // without re-entering or manually asking for another preview.
        setAttempted(false);setReview(undefined);submitting.current="";
        economic=false;
        await Promise.all([
          queryClient.invalidateQueries({queryKey:["personal-accounts"]}),
          queryClient.invalidateQueries({queryKey:["accounts"]}),
        ]);
        if(!mounted.current)return;
        if(ticket){
          try{
            const intent=orderDraft(form,orderId,zh);
            const chosen=activeAccount?.account_id;
            if(!chosen)throw Error("Account reference unavailable");
            const next=await manualLiveReview(intent,chosen,language);
            if(next.market_only){setReview(next);setMessage("");return;}
            if(!next.account_only){setReview(next);setMessage(t("账户已启用，尚未提交订单。请核对并确认这一笔。","Account enabled; no order submitted. Review and confirm this order."));return;}
          }catch(e){
            setMessage(t("账户已启用，但订单预览未完成；尚未提交。","Account enabled, but the order preview is incomplete; nothing was submitted. ")+String(e));
            return;
          }
        }
        setReview(undefined);
        setMessage(t("个人账户已启用，尚未提交订单。请重新预览。","Account enabled. No order submitted. Preview the order again."));
        return;
      }
      setConfirmedTicket(ticket);
      const label=reply.status==="AWAITING_JOURNAL"
        ?t("提交结果待核对。请按原请求号查询，不要重发。","Submission pending verification. Check the original request. Do not resubmit.")
        :reply.status==="PERSONAL_ORDER_RECEIVED"
        ?t("服务已接收请求，请查询原请求查看发送和成交情况。","Service received the request. Check its delivery and fills.")
        :reply.status==="CONTRACT_COMMITTED"
        ?t("合同已写入账本，成交情况请查交易记录","Contract recorded. See Activity for execution status.")
        :reply.status;
      setMessage([label,reply.execution_id].filter(Boolean).join(" · "));
    } catch(e){
      if (String(e).includes("PREFLIGHT_NOT_SUBMITTED")) {
        economic=false;
        if(receipts.get(account)===review.id)receipts.delete(account);
        setAttempted(false);setReview(undefined);setMessage(t("未提交，可直接修改草稿。","Not submitted. Edit this draft. ")+String(e).split("PREFLIGHT_NOT_SUBMITTED").pop());
      } else setMessage(String(e)+" · "+t("请核查原回执，勿重复提交","Check the original receipt. Do not resubmit."));
    }
    finally{
      if(economic){
        void refreshEconomic();
        if(ticket && !review.account_only && activeAccount){
          const options=activityOptions(activeAccount.account_id,[account,market]);
          // Read only page one. Activity reuses this request and its normal freshness window.
          if(mounted.current)void queryClient.prefetchInfiniteQuery({...options,staleTime:0,pages:1});
          else void queryClient.invalidateQueries({queryKey:options.queryKey,exact:true});
        }
      }
      setBusy(false);
    }
  }
  async function stage(){
    setBusy(true);clear();
    try {const result=await importStrategyFile(kind,digest);if (result.imported && result.digest===digest) setStaged(digest);}
    catch(e){setMessage(String(e));}finally{setBusy(false);}
  }
  const rawOrder=(parsed?.single_execution as Contract)?.order??parsed?.order;
  const budget=pm && form.side==="BUY" && form.tif!=="GTC";
  const title=ticket?t("普通下单","Order ticket"):t("导入策略或订单","Import strategy or order");
  const asset=pm?[question,outcomes.find(x=>x.id===form.asset_id)?.name].filter(Boolean).join(" · "):[form.base,form.quote].filter(Boolean).join(" / ").toUpperCase();
  const info=ticket?[
    [t("标的","Instrument"),asset],[t("方向","Side"),form.side==="BUY"?t("买入","Buy"):t("卖出","Sell")],
    [t("限价","Price"),form.tif==="MARKET"?t("市价","Market"):form.price],[budget?t("含费预算","Budget"):t("数量","Quantity"),budget?form.total_pusd:form.quantity],
    [t("有效方式","Time in force"),form.tif],
    ...(needsPaymentCap(form)?[[t("最高支付（不含手续费）","Payment cap excluding fees"),form.payment_cap]]
      :boundPolicy?[]:[[t("本次预算","Ticket budget"),form.capital]]),
    [t("截止（本地时间）","Expiry (local time)"),form.expires_at]
  ]:[
    [t("类型","Type"),rawOrder?t("单次订单","Single order"):strategy?kind:""],
    [t("标的","Instrument"),binding?.instrument??binding?.outcome??parsed?.outcome],
    [t("策略","Strategy"),request?.manifest?.strategy_id],
    [t("单笔上限","Order cap"),(parsed?.limits as Contract)?.max_order??parsed?.max_order??extra.max_order],
    [t("截止","Expiry"),(parsed?.validity as Contract)?.expires_at??parsed?.expires_at??extra.expires_at]
  ];
  const sourceName=(source:string|null|undefined)=>source==="EXPLICIT"?t("你明确设置","Set explicitly")
    :source==="TICKET"?t("历史订单带入","Carried from an earlier ticket")
    :source==="DEFAULT"?t("账户默认","Account default")
    :t("来源未知","Unknown source");
  const bounded=(value:string|null|undefined)=>value===unbounded
    ? t("未设额外本机上限，仅受可用资金与原生风控约束","No extra local ceiling; funds and native risk controls still apply")
    : value??"—";
  const positionAmount=(value:string|null|undefined)=>!value?t("未提供","Not reported")
    : /^0(?:\.0+)?$/.test(value)?t("未启用","Off"):value+" "+(ticketDefaults?.quote??"");
  const orderLimits=ticketDefaults?[
    [t("单笔上限","Order cap"),bounded(ticketDefaults.max_order),sourceName(ticketDefaults.sources.max_order_notional)],
    ...(ticketDefaults.venue==="binance"?[
      [t("手动账持仓金额上限","Manual book position cap"),positionAmount(ticketDefaults.max_position_notional),sourceName(ticketDefaults.sources.max_position_notional)],
      [t("全账户持仓金额上限","Account position cap"),positionAmount(ticketDefaults.max_account_position_notional),sourceName(ticketDefaults.sources.max_account_position_notional)],
    ]:[]),
  ]:[];
  const policyRows=ticketDefaults?[
    [t("账户资金上限","Account capital ceiling"),bounded(ticketDefaults.capital),sourceName(ticketDefaults.sources["capital.cap"])],
    ...orderLimits,
    [t("在途上限","In-flight ceiling"),bounded(ticketDefaults.max_in_flight_notional),sourceName(ticketDefaults.sources.max_in_flight_notional)],
    [t("最低订单金额","Minimum order"),ticketDefaults.min_order_notional??"—",sourceName(ticketDefaults.sources.min_order_notional)],
    [t("活动单上限","Open order limit"),ticketDefaults.max_open_orders===Number.MAX_SAFE_INTEGER?t("未设额外上限","No extra limit"):String(ticketDefaults.max_open_orders??"—"),sourceName(ticketDefaults.sources.max_open_orders)],
    [t("价格带","Price band"),ticketDefaults.price_band_bps==null?t("未启用","Off"):`${ticketDefaults.price_band_bps} bps`,sourceName(ticketDefaults.sources.price_band_bps)],
    [t("费率上限","Fee ceiling"),ticketDefaults.fee_upper_bps==null?"—":`${ticketDefaults.fee_upper_bps} bps`,ticketDefaults.product==="SPOT"?t("账户费率上限，交易对规则另行核验","Account ceiling. Pair rules checked separately."):t("账户绑定的市场参数","Bound market parameter")],
  ]:[];
  if(ticket && boundPolicy && ticketDefaults?.product==="SPOT"){
    for(const [name,value,source] of orderLimits){
      info.push([name,value+" · "+source]);
    }
  }
  return <div className="dealing">
    <section className="panel personal-account-bar" aria-label={t("当前交易账户","Current trading account")}>
      {accountsQuery.error?<p role="alert" className="error">{faultMessage(accountsQuery.error)}</p>:!accountsQuery.data?<p className="muted small">{t("正在核对交易账户…","Checking trading accounts…")}</p>:accountRows.length===0?
        <p className="muted small">{t("尚未添加交易账户。请到“设置 → 交易账户”添加。","No trading account yet. Add one in Settings → Accounts.")}</p>:<>
        {accountRows.length>0?<label>{t("交易账户","Trading account")}<select value={accountId??""} disabled={busy||recovering||(attempted&&!confirmedTicket)} onChange={e=>chooseAccount(e.target.value||null)}>
          <option value="">{t("按别名选择账户","Choose an account by alias")}</option>
          {accountRows.map(row=><option key={row.account_id} value={row.account_id}>{row.environment==="LIVE_CONTROLLED"?t("受控实盘 · ","Controlled live · "):""}{row.alias} · {row.venue==="binance"?"Binance":"Polymarket"} · {row.product}</option>)}
        </select></label>:null}
        {activeAccount?<div className="toolbar">
          <span className="muted small">{activeAccount.venue==="binance"?"Binance":"Polymarket"} · {activeAccount.product==="PREDICTION_CLAIM"?"Prediction":activeAccount.product} · <strong>{activeAccount.alias}</strong></span>
          <span className={`dot ${accountStatusTone(activeAccount)}`} aria-hidden/>
          <strong>{page==="funding" && t("下单状态 · ","Order status · ")}{accountStatusLabel(activeAccount,language)}</strong>
          {activeAccount.allowed_actions.includes("resume")?<button disabled={recovering||busy} onClick={()=>void recoverAccount()}>{recovering?t("正在恢复…","Connecting…"):t("连接 / 恢复账户","Connect / restore account")}</button>:null}
          {activeAccount.service_status==="control_unavailable"?<button className="ghost" disabled={accountsQuery.isFetching||busy} onClick={()=>void accountsQuery.refetch()}>{t("重试查询","Retry query")}</button>:null}
        </div>:accountRows.length>0?<p className="muted small">{t("请在上方「交易账户」中按别名选择本次交易账户。","Choose an account by alias in Trading account above.")}</p>:null}
        {activeAccount?.service_status==="control_unavailable"?<p role="alert" className="muted small">{t("无法确认原账户服务状态，未据此启动任何写入者或恢复。","The original account service state could not be confirmed. No writer or recovery was started from that result.")}</p>:null}
        {activeAccount?.service_status==="emergency_stopped"?<p role="alert" className="muted small">{t("用户紧急停止仍然生效，普通恢复不会解除。","Your emergency stop remains active. Ordinary recovery does not clear it.")}</p>:null}
        {activeAccount?.service_status==="needs_review"?<p role="alert" className="muted small">{t("需先核对成交或库存；此前不会接受新单。","Reconcile venue history before placing an order.")} {missingEvidenceLabel(activeAccount.missing_evidence,language)}</p>:null}
        {activeAccount?.service_status==="needs_repair"?<p role="alert" className="muted small">{t("已有绑定待修复；未重建账户或重置余额。","An earlier binding needs repair. No account was rebuilt and balances were not reset.")}</p>:null}
        {!attempted&&receipts.has(account)&&<p className="muted small">{t("本账户上次提交，请按原回执核对","Last submission on this account. Check the original receipt")} · <code>{receipts.get(account)}</code></p>}
      {recoveryNotice?<p role="alert" className="error">{recoveryNotice}</p>:null}
      </>}
    </section>
    <nav aria-label={t("交易操作","Trading actions")}>
    {Object.entries({order:t("普通下单","Order"),funding:t("资金与风控","Funds & risk"),import:t("导入合同","Import contract"),inbox:t("Agent 提案","Agent proposals"),manage:t("我的合同","My contracts"),history:t("交易记录","Activity")}).map(([key,name])=>
      <button key={key} disabled={busy} aria-pressed={page===key} onClick={()=>{if(page!==key){setChange(undefined);setPage(key);if(!attempted)clear();}}}>{name}</button>)}
    </nav>
    {page==="funding" ? activeAccount && <FundingPage language={language} strategyId={fundingTarget}
      controlled={activeAccount.environment==="LIVE_CONTROLLED"} scope={{environment:"live",account_id:activeAccount.account_id}}
      onActivity={()=>setPage("history")} onManage={()=>{setChange(undefined);setPage("manage");}}/> : page==="inbox"&&!attempted?<ProposalInbox zh={zh} load={(data,origin)=>{
      const proposal=JSON.parse(data);
      if(proposal.schema==="myrmeon-operation-proposal/1"){
        setChange({...proposal,origin});setPage("manage");return;
      }
      clear();setText(data);setSource(origin);setExtra({});setStaged("");setPage("import");
    }}/>:page==="history"?<><AccountActivity language={language} scope={[account,market]} account={activeAccount?.account_id??null}/><TradingRecords language={language} mode="LIVE"/></>:page==="manage"?<ContractManagement language={language} draft={change} submitted={attempted&&!confirmedTicket?review?.id:undefined}/>:attempted?
    <section className="panel"><h3>{t("提交回执","Submission receipt")}</h3><p>{review?.id}</p><p role="status">{message}</p>
      {confirmedTicket?<button onClick={()=>setPage("history")}>{t("查看原请求","Check original request")}</button>:<button onClick={()=>setPage("manage")}>{t("核查合同状态","Inspect contract")}</button>}
      {confirmedTicket && ticket && <button disabled={busy} onClick={()=>{
        clear();setAttempted(false);setConfirmedTicket(false);setOrderId(crypto.randomUUID());
        setForm(v=>({...v,price:"",quantity:"",total_pusd:"",cost:"",payment_cap:""}));
      }}>{t("同一账户再下一单","New order on this account")}</button>}
      <button className="ghost" disabled={busy} onClick={newDraft}>{t("新建草稿","New draft")}</button></section>:
    <div className="deal-grid">
      <section className="panel"><h2>{title}</h2>
      <fieldset disabled={disabled}>
      {incompleteSpot?<p className="wide" role="alert">{t("已绑定的现货交易对或账户限额不完整。请核对账户设置后再检查订单。","Bound spot pair or account limits are incomplete. Check account settings before order review.")}</p>:ticket?<>
        {boundPolicy?<p className="wide"><strong>{ticketDefaults?.venue==="binance"?(ticketDefaults.product==="PERP"?"Binance USD-M":"Binance Spot"):"Polymarket"} · {ticketDefaults?.instrument??ticketDefaults?.base+" / "+ticketDefaults?.quote}</strong><br/><small>{spotReview?t("账户初始交易对。下方可填写同计价币的候选现货交易对。","Initial pair. You can propose another spot pair with the same quote asset below."):t("使用所选账户绑定的市场。要切换场所或产品，请在顶部选择另一账户或到设置添加。","Uses the market bound to this account. To change venue or product, select another account above or add one in Settings.")}</small></p>:
        <label className="wide">{t("交易市场","Market")}<select value={form.product} onChange={e=>{const product=e.target.value;chooseProduct(product);clear();setOrderId(crypto.randomUUID());setForm({product,side:"BUY",tif:"GTC"});}}>
          <option value="SPOT">Binance Spot</option><option value="PERP">Binance USD-M</option><option value="PREDICTION_CLAIM">Polymarket</option></select></label>}
        {pm?<><label>{t("市场编号","Market ID")}<input value={form.lookupId??""} inputMode="numeric" onChange={e=>update("lookupId",e.target.value)}/></label>
        <button type="button" disabled={!form.lookupId} onClick={()=>lookup(form.lookupId)}>{t("读取公开市场","Load public market")}</button>
        {!boundPolicy&&<details className="wide"><summary>{t("手动输入市场元数据（高级）","Enter market metadata (advanced)")}</summary>{field("market")}</details>}
        {question&&<strong className="wide">{question}</strong>}<label>{t("结果方向","Outcome")}<select value={form.asset_id??""} onChange={e=>{const id=e.target.value;if(id&&form.lookupId)void lookup(form.lookupId,id);else update("asset_id",id);}}><option value="">{t("选择结果","Select outcome")}</option>{outcomes.map(o=><option key={o.id} value={o.id}>{o.name}</option>)}</select></label>{!boundPolicy&&field("tick_size")}{form.quoteText&&form.asset_id&&<small className="wide">{form.quoteText} · {t("公开快照仅供参考；本单仍按账户绑定费率和保护价校验","Public snapshot only. The order is still checked against bound fees and protective bounds.")}</small>}</>:
        <>{spotReview?<>{field("base")}
          <p><strong>{asset}</strong><br/><small>{t("计价币固定。候选交易对须经服务核验规则、归属和行情，完成登记后方可交易。","Quote asset is fixed. Trading requires service checks of rules, ownership and market data, plus registration.")}</small></p>
          {form.base && form.base.trim().toUpperCase()!==ticketDefaults.base &&
            <p className="wide" role="status">{t("候选交易对尚未核验。缺少行情时无法立即提交。仅限价挂单可明确选择等待，仍须通过服务审核。","Unverified candidate. Immediate submission requires market data. Only a resting limit order can opt into waiting, subject to service review.")}</p>}
        </>:boundPolicy?<p className="wide"><strong>{form.base?.toUpperCase()} / {form.quote?.toUpperCase()}</strong><br/><small>{candidatePaused?t("账户尚未就绪。保留候选交易对草稿，暂停审核。","Account not ready. Candidate draft retained. Review paused."):t("交易对来自所选账户；要更换市场请选择相应账户。","The pair comes from the selected account. Choose the matching account to change market.")}</small></p>:<>{field("base")}{field("quote")}</>}</>}<label>{t("方向","Side")}<select value={form.side} onChange={e=>update("side",e.target.value)}><option value="BUY">{t("买入","Buy")}</option><option value="SELL">{t("卖出","Sell")}</option></select></label>
        <label>{t("交易方式","Order type")}<select value={form.tif} onChange={e=>update("tif",e.target.value)}>{(pm?["FAK","FOK","GTC"]:["MARKET","GTC","IOC","FOK"]).map(k=><option key={k} value={k}>{k==="MARKET"?t("市价","Market"):k==="GTC"?t("限价挂单","Resting limit"):t("立即成交","Immediate")} · {k}</option>)}</select></label>
        <small className="wide">{form.tif==="MARKET"?t("按市场流动性成交，不指定限价，可能有滑点。","No limit price. Slippage possible."):form.tif==="GTC"?t("可立即成交，余量持续挂单，授权到期不会自动撤单。","May fill immediately. Remainder stays open beyond authorization expiry."):form.tif==="FOK"?t("按限价或更优价格全部成交，否则取消。","Fill in full at limit or better, otherwise cancel."):t("按限价或更优价格立即成交，未成交部分取消。","Fill immediately at limit or better. Cancel remainder.")}</small>
        {form.tif!=="MARKET"&&field("price")}{field(budget?"total_pusd":"quantity")}
        {needsPaymentCap(form)&&<>{field("payment_cap")}<small>{t("按指定数量买入。最高支付金额以计价资产填写，手续费另计。","Buy the specified quantity. Enter the maximum spend in quote currency. Fees are reserved separately.")} {form.quote?.toUpperCase()}</small></>}
        {form.product==="PERP"&&<label>{t("仓位控制","Exposure")}<select value={form.reduce_only??"no"} onChange={e=>update("reduce_only",e.target.value)}><option value="no">{t("允许开仓","Allow opening")}</option><option value="yes">{t("只减仓","Reduce only")}</option></select></label>}
        {form.product==="SPOT"&&form.side==="SELL"&&<>{field("cost")}<small>{t("首次导入库存需填写成本。卖出后续订单分账中的持仓请留空。","Enter cost for initial inventory only. Leave blank to sell from the existing ticket book.")}</small></>}
        <h3 className="wide">{boundPolicy?t("本账户限额（只读）","This account's limits (read-only)"):t("资金与限额","Funding and limits")}</h3>
        {boundPolicy?<>
          <dl className="rows wide">{policyRows.map(([k,v,s])=><div key={k}><dt>{k}</dt><dd><strong>{v}</strong><br/><small className="muted">{s}</small></dd></div>)}</dl>
          <p className="wide muted small">{t("普通订单沿用以上已保存的账户设置，不需要重复填写，也不会因这一单改变。显式限额原样保留；价格带留空即关闭。交易所规则仍生效。","Ordinary orders reuse the saved account settings above. They are not asked again and are not changed by this order. Explicit limits stay exactly as recorded; an empty price band is off. Venue rules still apply.")}</p>
        </>:<>
          {field("capital")}{!needsPaymentCap(form)&&field("max_order")}{!pm&&field("max_position_notional")}{field("fee_upper_bps")}
          {form.product==="PERP"&&margins.map(field)}
          <details className="wide"><summary>{t("首次启用时的可选限额","Optional limits for first activation")}</summary>
            <small>{t("只有你在首次启用个人账户时明确填写，才设置本机最低金额、活动单、在途或价格带；留空表示不额外设置，不会填入零、无穷或猜测的费率。价格带留空就是关闭，不存在默认 500 bps。交易所规则仍生效。","Only values you explicitly enter during first activation set local minimums, open-order, in-flight or price-band limits. Blank means no extra local setting; no zero, infinity or guessed fee is substituted. A blank price band is off, not a default 500 bps. Venue rules still apply.")}</small>
            {["min_order_notional","max_open_orders","max_in_flight_notional","price_band_bps"].map(field)}
          </details>
        </>}
        {field("expires_at")}
        {form.tif==="GTC" && <label className="wide">
          <input type="checkbox" checked={form.wait==="yes"} onChange={e=>update("wait",e.target.checked?"yes":"no")}/>
          {t("若账户或行情暂未就绪，允许在截止前自动提交本单","Allow automatic submission before expiry if account or market data is temporarily unavailable")}
        </label>}
      </>:<>
        <label className="wide">{t("选择合同文件 (.json)","Choose contract (.json)")}<input type="file" accept=".json" onChange={async e=>{
          const file=e.target.files?.[0];if(!file)return;clear();setSource("");setText("");setExtra({});setBusy(true);
          try{if(file.size>500000)throw Error("500 KB maximum");setText(await file.text());}catch(error){setMessage(String(error));}finally{setBusy(false);}
        }}/></label>
        {source&&text&&<p className="wide">{t("提案来源","Proposal source")} · <bdi>{source}</bdi> · {t("请自行核对全部内容","Review all fields yourself")}</p>}
        <label className="wide">{t("或粘贴合同内容","Or paste contract JSON")}<textarea value={text} rows={6} spellCheck={false} onChange={e=>{clear();setSource("");setText(e.target.value);setExtra({});}}/></label>
        {external&&<div className="wide"><p>{kind} · SHA-256</p><code>{digest}</code>
          <p>{t("只导入信任的文件。导入仅校验和保存，不运行代码。","Only choose trusted files. Import verifies and stores the file without running it.")}</p>
          <button type="button" onClick={stage}>{staged===digest?t("文件已核验","Verified"):t("选择策略文件","Choose strategy file")+(kind==="PYTHON"?" (.py)":" (.exe)")}</button></div>}
        {missing.map(field)}
      </>}
      {parseError&&<p className="wide" role="alert">{parseError}</p>}
      </fieldset></section>
      <aside className="panel"><h2>{review?t("最终确认","Confirm details"):t("提交预览","Preview")}</h2>
        {review?<><pre>{review.summary}</pre><p>{review.market_only?t("仅准备行情，不会排队或提交订单。下单前须另行审核和确认。","Prepare market data only. No order will be queued or submitted. Trading requires a separate review and confirmation."):review.account_only?t("本次仅启用账户","Account activation only"):t("确认将使用真实资金","Confirmation uses real funds")}</p>
          <button className="deal-primary" disabled={busy||candidatePaused||incompleteSpot} onClick={confirm}>{review.market_only?t("确认准备行情","Prepare market data"):review.account_only?t("确认启用账户","Enable account"):t("确认并提交","Confirm and submit")}</button>
          <button disabled={busy} className="ghost" onClick={clear}>{t("返回编辑","Edit")}</button></>:<>
          <dl>{info.map(([k,v])=><div key={String(k)}><dt>{String(k)}</dt><dd>{String(v||"—")}</dd></div>)}</dl>
          <p>{t("检查时不会下单。核对摘要后，由你确认提交。请勿粘贴密钥。","Review sends no order. Confirm after checking the summary. Keep keys out of this form.")}</p>
          <button className="deal-primary" disabled={disabled||candidatePaused} onClick={prepare}>{ticket?t("检查订单","Review order"):t("检查合同","Review contract")}</button>
        </>}
        {busy&&<p role="status">{t("正在处理…","Working…")}</p>}
        {message&&<p role="alert">{message}</p>}
      </aside>
    </div>}
  </div>;
}
