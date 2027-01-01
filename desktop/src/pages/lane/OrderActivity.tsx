import { useEconomicRefresh } from "../../refresh";
import { usePendingActivity, useReviews, ReviewAction } from "./ReviewInbox";
import type { PersonalAccountStatus } from "../../api";
import {useEffect, useRef, useState} from "react";
import {infiniteQueryOptions, useInfiniteQuery, useQuery, useQueryClient, type QueryClient} from "@tanstack/react-query";
import {operatorContract, operatorHistory, personalActivity, type OperatorOrder, type OperatorReceipt} from "../../api";
import type {Language} from "../../i18n";
import {faultMessage} from "../../personalAccounts";
import {perpetualHistoryTargets} from "./contractPage";
import {orderPage, venueTradeId} from "./orderHistory";
import {activitySnapshot, type ActivityCursor, type OrderContract} from "./accountOrders";

import {refusal} from "./orderFailure";

type Row = Record<string,unknown>;
const names: Record<string,string> = {
 AWAITING_JOURNAL:"等待日志确认",WAITING:"等待就绪",WITHDRAWN:"已撤回",NOT_STARTED:"尚未发送",
 INSTALLED:"等待发送", SENT:"等待交易所确认", ACKED:"已受理", PARTIALLY_FILLED:"部分成交", FILLED:"已成交",
 CANCELED:"已撤销", EXPIRED:"已过期", REJECTED:"已拒绝", PROVEN_NOT_SENT:"确认未发送", UNKNOWN:"结果待核对",
 ORDER_INSTALLED:"本地登记", WRITER_STARTED:"开始写入", HANDED_OFF:"已交付发送", ORDER_ACKNOWLEDGED:"收到回报",
 ORDER_TERMINAL:"终态确认", FILL_APPLIED:"成交入账", RESERVATION_RELEASED:"释放预留", ORDER_SENT:"已发送",
 CANCEL_REQUESTED:"已申请撤单", CANCEL_WRITER_STARTED:"开始发送撤单", CANCEL_HANDED_OFF:"撤单已交付",
 CANCEL_PROVEN_NOT_SENT:"撤单未发送", CANCEL_POSSIBLY_SENT:"撤单结果待核对", POSSIBLY_SENT:"可能已发送",
 WRITE_FAILED:"写入失败", STOP_CLOSED:"停机拦截", BUY:"买入",SELL:"卖出", ACCEPTED:"已接受", NO_ORDER:"无订单",
 EXPIRED_BEFORE_DISPATCH:"发送前已过期", AWAITING_ACCOUNT_SYNC:"账户首次核对中",AWAITING_ACCOUNT_RECHECK:"正在重新核对账户",ACCOUNT_PROTECTION_BLOCKED:"账户保护状态异常",
 ACCOUNT_CONFLICT:"账户核对存在差异",ACCOUNT_SYNC_REQUIRED:"需要核对账户",ACCOUNT_EVIDENCE_EXPIRED:"账户核对已过期",
 ACCOUNT_GENERATION_CHANGED:"账户授权已变更",ACCOUNT_LOSS_PROTECTION:"账户亏损保护",STRATEGY_LOSS_PROTECTION:"策略亏损保护",
 ACCOUNT_MARK_EXPIRED:"账户估值已过期",STRATEGY_MARK_EXPIRED:"策略估值已过期",EXIT_POLICY_BLOCKED:"退场策略限制",
 RISK_RESTRICTED:"风控限制",REDUCE_ONLY:"仅允许减仓",SEND_GATE_CLOSED:"已禁止发送",
 RISK_LIMIT:"超过本机风控限制",SINGLE_CONTRACT_CONSUMED:"本次委托已决策",
 INSUFFICIENT_FUNDS:"可用资金不足", INSUFFICIENT_INVENTORY:"可卖库存不足", INSUFFICIENT_FEE_ASSET:"手续费资产不足",
 INSUFFICIENT_MARGIN:"保证金不足", INSUFFICIENT_BALANCE:"可用余额不足", BALANCE_OR_ALLOWANCE:"余额或授权额度不足",
 INVALID_EXPIRATION:"有效期无效",POST_ONLY_WOULD_CROSS:"仅挂单委托会立即成交", FOK_NOT_FILLED:"无法全部成交",
 FAK_NO_MATCH:"没有可成交的对手单", WRITER_QUEUE_FULL:"发送队列已满",WRITER_CHANNEL_CLOSED:"发送通道关闭",
 SEALED_BEFORE_HANDOFF:"发送前已封止",INVALID_REQUEST:"请求无效",INVALID_TIMESTAMP:"时间戳无效",
 INVALID_SIGNATURE:"签名无效",INVALID_PARAMETER:"参数无效",INVALID_PRECISION:"精度无效",INVALID_ORDER_TYPE:"订单类型无效",
 INVALID_SYMBOL:"交易标的无效",CREDENTIAL_OR_PERMISSION:"凭证或权限异常",WOULD_TRIGGER_IMMEDIATELY:"订单将立即触发",
 REDUCE_ONLY_REJECTED:"只减仓委托被拒",POSITION_SIDE_MISMATCH:"持仓方向不匹配",REDUCE_ONLY_CONFLICT:"只减仓委托冲突",
 ORDER_TYPE_UNSUPPORTED:"不支持该订单类型",ORDER_REJECTED:"交易所未说明具体原因",
};
const txt=(v:unknown)=>v==null||v===""?"—":String(v);
export const time=(ns:unknown)=>{
 if(!ns)return "—";
 const date=new Date(typeof ns==="string" && /^\d{7,}$/.test(ns)?Number(ns.slice(0,-6)):Number(ns)/1e6);
 return Number.isFinite(date.getTime())?date.toISOString().slice(0,23).replace("T"," "):"—";
};
const reasons: Record<string,[string,string]> = {
 PROVEN_NOT_SENT:["确认未发送","Confirmed unsent"],
 RESTART_REVIEW_REQUIRED:["服务已重启，需重新审核","Service restarted. Review required"],
 WITHDRAWN_BEFORE_DISPATCH:["发送前已撤回","Withdrawn before dispatch"],
 EXECUTION_BOOK_STALE:["盘口数据已过期","Order book is out of date"],
 EXECUTION_BOOK_INCOMPLETE:["盘口报价不完整","Order book is missing a valid bid or ask"],
 EXECUTION_BOOK_SESSION_PENDING:["行情连接已断开","Market data disconnected"],
 EXECUTION_BOOK_SOURCE_PENDING:["等待行情订阅","Waiting for market data subscription"],
 EXECUTION_BOOK_CUT_PENDING:["等待盘口快照","Waiting for an order book snapshot"],
 EXECUTION_BOOK_BASIS_PENDING:["等待参考价格","Waiting for a reference price"],
 EXECUTION_BOOK_CLOSED:["行情连接已关闭","Market data connection closed"],
 SERVICE_UNAVAILABLE:["本机交易服务暂不可用","Local trading service unavailable"],
 JOURNAL_UNAVAILABLE:["本机交易日志不可用","Local trading journal unavailable"],
 GATEWAY_DISCONNECTED:["交易网关已断开","Trading gateway disconnected"],
 SERVICE_BACKPRESSURE:["交易服务繁忙","Trading service busy"],
};
export function orderReviewError(error:unknown, lang:Language){
 const message=faultMessage(error);
 const code=message.match(/(?:订单未提交|Order not submitted) · ([A-Z_]+)/)?.[1];
 return code && reasons[code] ? (lang==="zh"?"订单未提交 · ":"Order not submitted · ")+label(code,lang) : message;
}

export function label(key:unknown,lang:Language){
 const value=txt(key);
 if(value==="ACKED")return lang==="zh"?"交易所已受理":"Venue acknowledged";
 if(value==="SENT")return lang==="zh"?"等待交易所确认":"Awaiting venue confirmation";
 if(Object.hasOwn(reasons,value))return reasons[value][lang==="zh"?0:1];
 return lang==="zh"?names[value]??value:value.replaceAll("_"," ").toLowerCase();
}

export function OrderRefusal({order, language, admission = false}: {
 order: Row; language: Language; admission?: boolean;
}) {
 const info = refusal(order, language, label, admission);
 return info ? <>{info.heading}{info.category && <> · <code>{info.category}</code></>}
   {info.advice && <> · {info.advice}</>}</> : null;
}

export function transportText(row:Row,zh:boolean){
  if (row.handed_off === true) return zh ? "已交付发送" : "Handed off";
  if (row.writer_started === true) return zh ? "已开始写入，尚无交付记录" : "Write started, handoff unconfirmed";
  return "";
}

export function liabilityText(value:unknown,zh:boolean,originalContract=false){
  switch(value){
    case "NONE":return zh?"本单无剩余预留或待补成交":"No remaining order hold or missing fills";
    case "BOOK_SETTLEMENT_DUE":
      if(originalContract)return zh?"分账有欠款，无法归属到本合同":"Book balance due · contract share unknown";
      return zh?"所属分账有待结算欠款，请核对":"Outstanding balance due on this book";
    case "SETTLEMENT_PENDING":return zh?"待结算，仍需核对":"Settlement pending";
    case "FEE_PENDING":return zh?"结算费用待补证":"Settlement fees pending";
    case "PARTIAL_AND_RESERVED":return zh?"部分成交，仍有预留":"Partial fill, funds still reserved";
    case "RESERVED":return zh?"资金仍预留":"Funds reserved";
    default:return zh?"结算状态待核对":"Settlement unverified";
  }
}

function cancelText(value:string,zh:boolean){
  switch(value){
    case "CANCEL_HISTORY_UNVERIFIED":return zh?"撤单记录不完整，请勿重复提交":"Cancellation history incomplete. Do not retry.";
    case "PENDING":case "CANCEL_REQUESTED":return zh?"撤单已申请":"Cancellation requested";
    case "CANCEL_WRITER_STARTED":return zh?"正在发送撤单":"Sending cancellation";
    case "CANCEL_HANDED_OFF":return zh?"撤单已交付发送":"Cancellation handed off";
    case "CANCEL_POSSIBLY_SENT":return zh?"撤单可能已发送，结果待核对":"Cancellation possibly sent, outcome unknown";
    case "CANCEL_PROVEN_NOT_SENT":return zh?"撤单确认未发送":"Cancellation confirmed unsent";
    case "CANCEL_REFUSED":return zh?"撤单被拒，原单状态待核对":"Cancellation refused. Order status unverified.";
    case "CANCEL_REFUSED_OPEN":return zh?"上次撤单被拒，核对时原单仍有余量":"Cancellation refused. Open remainder verified at last check.";
    default:return zh?"撤单状态待核对":"Cancellation unverified";
  }
}

export function orderProgress(o:Row, zh:boolean) {
  const cancel=String(o.cancel_state??o.cancel_transport??(o.cancel_attempt?"PENDING":""));
  // A refusal alone cannot authorize another attempt. Only the separate
  // native observation resolves it, and current authority is checked below.
  const verifiedOpen=cancel==="CANCEL_REFUSED_OPEN" && (o.state==="ACKED" || o.state==="PARTIALLY_FILLED");
  const unresolvedCancel=!!cancel && cancel!=="CANCEL_PROVEN_NOT_SENT" && !verifiedOpen;
  const terminal=["FILLED","CANCELED","EXPIRED","PROVEN_NOT_SENT","REJECTED"].includes(String(o.state));
  const progress=cancel?(terminal?(zh?"撤单记录 · ":"Cancellation history · "):"")+cancelText(cancel,zh):"";
  const canCancel=o.cancelable===true && !unresolvedCancel && !terminal && o.state!=="UNKNOWN";
  return {terminal,unresolvedCancel,progress,canCancel};
}

function Cancel({id,order,zh,onChanged,account,requestId,revision,nativeRow}: {
  id?:string; order:string; zh:boolean; onChanged?:()=>void;
  account?:string; requestId?:string; revision?:string; nativeRow?:Row;
}){
  const [pending,setPending]=useState<{revision:string;row:OperatorOrder}>();
  const [busy,setBusy]=useState(false);
  const [note,setNote]=useState("");
  const native=!!account && !!requestId && !!revision;
  const inFlight=useRef(false);
  async function check(confirm=false){
    if(inFlight.current || (confirm && !pending))return;
    inFlight.current=true;
    // Consume this review before IPC, even if the reply is lost.
    setPending(undefined);
    setBusy(true);setNote("");
    try{
      if(native){
        if(confirm){
          if(!pending || pending.row.id!==order || pending.revision!==revision ||
              !nativeRow || nativeRow.id!==order || nativeRow.revision!==revision || !orderProgress(nativeRow,zh).canCancel){
            setNote(zh?"订单已变化，请重新核对。":"Order changed. Review it again.");
            onChanged?.();
            return;
          }
          try{
            await operatorContract({account:account!,request_id:requestId!,operation:"CANCEL",order,order_revision:pending.revision});
            setNote(zh?"正在核对撤单结果，请以原订单终态为准。":"Checking cancellation. Verify the final order state.");
          }catch{
            setNote(zh?"撤单结果未知，请核对原订单，勿重复提交。":"Cancellation outcome unknown. Verify the original order before retrying.");
          }finally{onChanged?.();}
        }else if(nativeRow && nativeRow.id===order && revision && nativeRow.revision===revision && orderProgress(nativeRow,zh).canCancel){
          // Keep the native state, original quantity, fills and cancellation status.
          setPending({revision,row:{...nativeRow,id:order,revision,cancelable:true} as OperatorOrder});
        }else setNote(zh?"当前不可撤，请刷新原请求。":"Cancellation unavailable. Refresh the original request.");
        return;
      }
      if(!id)throw Error("Missing original contract identity");
      const request:Record<string,string>={id,order,operation:"STATUS"};
     if(confirm && pending)Object.assign(request,{operation:"CANCEL",revision:pending.revision,order_revision:pending.row.revision});
     const s=await operatorContract(request);
     const row=s.orders?.find(o=>o.id===order);
     if(s.id!==id || !s.restored)throw Error();
      if(confirm){setNote(zh?"撤单请求已处理，请刷新核对终态。":"Request processed. Refresh to verify final status.");}
     else if(row&&orderProgress(row,zh).canCancel)setPending({revision:s.revision,row});
     else setNote(zh?"当前不可撤，请核对原合同。":"Cancellation unavailable. Check the contract.");
   }catch{setNote(zh?"结果未确认，请先核对原合同，勿重复提交。":"Unconfirmed. Verify the contract before retrying.");}
   finally{inFlight.current=false;setBusy(false);if(!native && confirm && pending)onChanged?.();}
 }
 return <div>{pending?<><p>{pending.row.instrument} · {pending.row.side} @ {pending.row.price} · {zh?"已成交":"Filled"} {pending.row.filled}</p>
 <p>{zh?"仅撤销此单未成交部分。撤单期间仍可能成交。":"Cancel only the remainder. Fills can still arrive."}</p>
 <button disabled={busy} onClick={()=>check(true)}>{zh?"确认撤销剩余订单":"Confirm cancellation"}</button>
 <button className="ghost" onClick={()=>setPending(undefined)}>{zh?"返回":"Back"}</button></>:
 <button className="ghost" disabled={busy} onClick={()=>check()}>{zh?"核对并撤单":"Review cancellation"}</button>}
 <span role="status">{note}</span></div>
}

type ActivityPage=Awaited<ReturnType<typeof personalActivity>>;
type ActivityRequest=ActivityPage["requests"][number];
type OpenContract = (target: OrderContract) => void;

const pendingFilter = 6;
function orderFilters(language: Language) {
 const tr = (a:string,b:string)=>language==="zh"?a:b;
 const filters:[string,string[]][]=[
  [tr("全部","All"),[]],[tr("挂单 / 已受理","Working / accepted"),["ACKED"]],[tr("部分成交","Partial"),["PARTIALLY_FILLED"]],
  [tr("已成交","Filled"),["FILLED"]],[tr("已撤销","Canceled"),["CANCELED"]],
  [tr("失败","Failed"),["PROVEN_NOT_SENT","REJECTED"]],[tr("待核对","Unknown"),["UNKNOWN"]],
  [tr("等待确认","Pending"),["INSTALLED","SENT","WAITING","AWAITING_JOURNAL"]],[tr("已过期","Expired"),["EXPIRED"]]];
 return filters;
}

function OrderFilters({filter, select, language, account}: {
 filter:number; select:(value:number)=>void; language:Language; account?:boolean;
}) {
 return <div className="toolbar">
   <span>{account ? (language==="zh"?"待核对含本账户全部页面":"Unknown covers the entire account")
     : (language==="zh"?"本页筛选":"Filter page")}</span>
   {orderFilters(language).map(([name],i)=><button key={i} className="ghost" aria-pressed={filter===i} onClick={()=>select(i)}>{name}</button>)}
 </div>;
}

export function Orders({rows,status,language,contract,onChanged,account,withdraw,busy,onContract,selectedOrder,historyTargets,accountFilter}:{accountFilter?:number;status?:PersonalAccountStatus;historyTargets?:Map<string,OrderContract>;rows:Row[];language:Language;contract?:string;onChanged?:()=>void;account?:string;withdraw?:(id:string)=>void;busy?:boolean;onContract?:OpenContract;selectedOrder?:string}){
 const zh=language==="zh", tr=(a:string,b:string)=>zh?a:b;
 const [localFilter, setLocalFilter] = useState(0);
 const filter = accountFilter ?? localFilter;
 const [open,setOpen]=useState("");
 const [reviewPage,setReviewPage]=useState(0);
 const inbox = !!account && filter === pendingFilter;
 const reviews = useReviews(inbox ? rows : undefined, account ?? "", status);
 const pages = Math.ceil(reviews.items.length / 25);
 const current = Math.max(0, Math.min(reviewPage, pages - 1));
 const filters = orderFilters(language);
 const visible = inbox ? reviews.items.slice(current * 25, current * 25 + 25).map(item => item.row)
   : rows.filter(o=>!filter || filters[filter][1].includes(String(o.state)));
 return <section className="order-activity">
 {accountFilter == null && <OrderFilters filter={filter} select={setLocalFilter} language={language}/>}
 {!account&&<p className="muted small">{tr("按最后记录显示。已受理不保证仍在挂单。未生成订单的本地拒绝请看决策记录。","Last recorded status. Acceptance does not prove a working order. See Decisions for local refusals before order creation.")}</p>}
 {inbox && reviews.failed && <p role="alert">{tr("无法保存待核对记录。","Could not save local reviews.")}</p>}
 {inbox && reviews.loading && <p role="status">{tr("正在核实…","Checking…")}</p>}
 {inbox && !reviews.loading && !visible.length && !reviews.failed && <p className="muted">{tr("暂无待核对记录。","No unresolved reviews on this account.")}</p>}
 {visible.map((o,i)=>{
 const request=o._request as ActivityRequest|undefined;
 const id=String(o.id??o.logical_order_id??""), k=id?"order-"+id:request?"request-"+request.request_id:"row-"+i, state=String(o.state);
 const historical = contract ? historyTargets?.get(id) : undefined;
 const target = historical ?? (o._source==="strategy" ? o._target as OrderContract|undefined : undefined);
 const linked=target && (historical || target.account===account) && onContract;
 const sourceLabel=o._source==="manual"?"manual":o._source==="strategy"?tr("策略 · ","Strategy · ")+txt(o._strategy_id)
   :o._source==="external"?tr("外部订单","External"):tr("未归属","Unassigned");
 const failure = request && !id
   ? request.failure && refusal({state, failure: request.failure}, language, label, true)
   : refusal(o, language, label);
 const showRequest = request && state !== "UNKNOWN";
 const detail=request&&<p>{tr("原请求","Original request")} · {request.request_id}
   {showRequest && !failure && request.reason && " · "+label(request.reason,language)}
   {!id && failure?.category && <> · <code>{failure.category}</code></>}
   {showRequest && request.write && " · "+label(request.write,language)}</p>;
 if(request && !id){
   const original=request.original_terms;
   const unit=original?.quantity_kind;
   const isBudget=unit==="TOTAL_PUSD";
   const unitLabel=isBudget?"pUSD":unit==="SHARES"?tr("份","shares"):unit==="BASE"?tr("基础资产","base units"):txt(unit);
   return <article key={k}>
   <button className="order-line order-with-source" aria-expanded={open===k} onClick={()=>setOpen(open===k?"":k)}>
     <span><strong>{original?txt(original.instrument):tr("原交易条款不可用","Original terms unavailable")}</strong>
       <small>{tr("请求","Request")} · {request.request_id}</small>
       {request._activity_ns&&<small>{tr("请求记录时间","Request recorded")} {time(request._activity_ns)} UTC</small>}</span>
     <span>{original?label(original.side,language):"—"}{original?.price!=null&&" @ "+txt(original.price)}
       {original&&<small>{txt(original.order_type)}{original.time_in_force&&" · "+original.time_in_force}
         {original.reduce_only===true&&" · "+label("REDUCE_ONLY",language)}</small>}</span>
     <span>{original?(isBudget?tr("原始预算 ","Original budget "):tr("数量 ","Quantity "))+txt(original.quantity)+" "+unitLabel:"—"}
       {original?.deadline_ns&&<small>{tr("发送截止","Send by")} {time(original.deadline_ns)} UTC</small>}</span>
     <span data-state={state}>{label(state,language)}
       {failure ? <small>{failure.heading}</small> : showRequest && request.reason && <small>{label(request.reason,language)}</small>}
       {showRequest && request.write && <small>{label(request.write,language)}</small>}
       {state==="UNKNOWN"&&<small>{tr("结果未知，请勿重复提交","Outcome unknown. Do not resubmit.")}</small>}
       {state==="AWAITING_JOURNAL"&&<small>{tr("确认前请勿重复提交","Do not resubmit while confirmation is pending")}</small>}
       {state==="WAITING"&&<small>{tr("就绪后可自动发送","May send automatically when ready")}</small>}
       {o.liability!=null&&o.liability!=="NONE"&&<small>{liabilityText(o.liability,zh)}</small>}
     </span><span className="order-source">{sourceLabel}</span><span>{open===k?"−":"+"}</span>
   </button>
   {inbox && <ReviewAction row={o} reviews={reviews} status={status} language={language}/>}
   {open===k&&<div className="order-detail">{detail}
     {failure?.advice && <p>{failure.advice}</p>}
     {original&&<p>{txt(original.venue)} · {txt(original.product)}
       {original.max_order!=null&&" · "+tr("单笔上限 ","Order cap ")+txt(original.max_order)}
       {original.fee_upper_bps!=null&&" · "+tr("费率上限 ","Fee cap ")+txt(original.fee_upper_bps)+" bps"}</p>}
   </div>}
   {o._source==="manual"&&state==="WAITING"&&withdraw&&Array.isArray(request.available_actions)&&request.available_actions.includes("WITHDRAW")&&
     <button className="ghost" disabled={busy} onClick={()=>withdraw(request.request_id)}>{tr("撤回请求","Withdraw request")}</button>}
 </article>;
 }
 const pusd=(o.buy_budget as Row)?.total_pusd;
 const budget=pusd??(o.quote_budget as Row)?.total;
 const budgetAsset=pusd!=null?"pUSD":o.budget_asset;
 const terms=o.native_order as Row|undefined;
 const {terminal,unresolvedCancel,progress,canCancel}=orderProgress(o,zh);
 const resting=state==="ACKED" && !!o.venue_order_id && !unresolvedCancel &&
   ["GTC","GTD"].includes(String(terms?.time_in_force??terms?.order_type)) &&
   ["LIMIT","LIMIT_MAKER","GTC","GTD"].includes(String(terms?.order_type)) &&
   String(o.filled_qty)==="0";
 const events=(Array.isArray(o.timeline)?o.timeline:[]) as Row[];
 const fills=(Array.isArray(o.fills)?o.fills:[]) as Row[];
 return <article key={k} className={linked?"order-with-contract":undefined}>
 <button className={account&&!linked?"order-line order-with-source":"order-line"} aria-expanded={open===k} onClick={()=>setOpen(open===k?"":k)}>
 <span><strong>{txt(o.instrument)}</strong>{id===selectedOrder&&<small className="ledger-selected">{tr("所选订单","Selected order")}</small>}
 <small>{tr("委托时间","Order created")} {time(o.created_logical_ns??o.created_ns)} UTC</small></span>
 <span>{label(o.side,language)} @ {txt(o.price)}</span>
 <span>{tr("已成交","Filled")} {txt(o.filled_qty)}{budget==null?" / "+txt(o.qty):""}{budget!=null&&<small>{tr("原始预算 ","Original budget ")}{txt(budget)}{budgetAsset?" "+txt(budgetAsset):""}</small>}</span>
 <span data-state={state}>{resting?tr("挂单中","Working"):label(state,language)}
 {transportText(o,zh)&&<small>{transportText(o,zh)}</small>}
 {progress&&<small>{progress}</small>}
 {o.liability!=null&&o.liability!=="NONE"&&<small>{liabilityText(o.liability,zh,!!selectedOrder)}</small>}
 {failure && <small>{failure.heading}</small>}</span>
 {account&&!linked&&<span className="order-source">{sourceLabel}</span>}
 <span>{open===k?"−":"+"}</span></button>
 {linked&&target&&<button type="button" className="ghost order-contract-link"
    aria-label={tr("查看原合同 · ","View original contract · ")+target.strategy+tr(" · 版本 "," · Version ")+target.generation}
    onClick={()=>linked(target)}><span>{target.strategy} <span aria-hidden>↗</span></span>
    <small>{tr("策略 · 版本 ","Strategy · Version ")}{target.generation}</small></button>}
 {inbox && <ReviewAction row={o} reviews={reviews} status={status} language={language}/>}
 {open===k&&<div className="order-detail">
 {detail}
 <p>{tr("订单","Order")} · {id||"—"}{failure?.category && <> · <code>{failure.category}</code></>}</p>
 {failure?.advice && <p>{failure.advice}</p>}
 {progress&&<p>{progress}{!terminal&&unresolvedCancel&&tr("。撤单期间仍可能成交，请勿重复提交。",". Fills can still arrive. Do not resubmit.")}</p>}
 {[o.reserved_cash,o.reserved_qty,o.reserved_fee,o.released].some(v=>v!=null&&Number(v)>0)&&<p>{tr("预留资金 / 数量","Reserved cash / quantity")} · {txt(o.reserved_cash)} / {txt(o.reserved_qty)} · {tr("单独预留手续费","Separate fee hold")} {txt(o.reserved_fee)} · {tr("已释放","Released")} {txt(o.released)}</p>}
 {events.length===0&&fills.length>0&&<section>
 <strong>{tr("成交明细","Fills")}</strong>
 {fills.map((fill,j)=><p key={j}>
 {fill.trade_occurrence_ns!=null?tr("成交时间","Trade time"):o.venue==="polymarket"?tr("区块时间","Block time"):fill.order_transaction_ns!=null?tr("订单处理时间","Order transaction time"):tr("成交记录时间","Fill recorded")}{" "}
 <time>{time(fill.trade_occurrence_ns??fill.order_transaction_ns??fill.at_ns)} UTC</time>
 {" · "}{txt(fill.qty)} @ {txt(fill.price)} · {tr("手续费","Fee")} {txt(fill.fee)} {txt(fill.fee_asset)}
 </p>)}
 </section>}
 {o._source==="strategy"&&!target&&<p>{tr("无法核实原合同。","Original contract unavailable.")}</p>}
 {events.map((e,j)=>{
   const trade = venueTradeId(o.venue, e);
   return <div key={j}>
 {j===1&&Number(o.omitted_events)>0&&<p>… {txt(o.omitted_events)} {tr("条中间事件已折叠","intermediate events omitted")}</p>}
 <time>{time(e.time_ns)} UTC</time> · {label(e.stage,language)} {e.report_kind?label(e.report_kind,language):""} {e.qty?txt(e.qty)+" @ "+txt(e.price)+" · "+txt(e.fee)+" "+txt(e.fee_asset):""}
 {trade&&<> · {tr("交易所成交编号","Venue trade ID")} <code>{trade}</code></>}</div>})}
 {(()=>{
   if(terminal||unresolvedCancel||state==="UNKNOWN")return null;
   const receipt=contract;
   const requestId=typeof o._request_id==="string"?o._request_id:undefined;
   if(account && o._source==="manual" && requestId && request?.request_id===requestId && canCancel && typeof o.revision==="string" && o.revision)
     return <Cancel key={o.revision} account={account} requestId={requestId} revision={o.revision}
       nativeRow={o} order={id} zh={zh} onChanged={onChanged}/>;
   if(account)return null;
   return receipt&&/^[a-f0-9]{64}$/.test(id)&&["SENT","ACKED","PARTIALLY_FILLED"].includes(state)&&<Cancel id={receipt} order={id} zh={zh} onChanged={onChanged}/>;
 })()}
 </div>}</article>})}
 {!inbox&&!visible.length&&<p>{tr("本页没有匹配订单","No matching orders on this page")}</p>}
 {inbox&&pages>1&&<div className="toolbar">
   <button className="ghost" disabled={!current} onClick={()=>setReviewPage(current-1)}>{tr("上一页","Previous")}</button>
   <span>{current+1} / {pages}</span>
   <button className="ghost" disabled={current+1>=pages} onClick={()=>setReviewPage(current+1)}>{tr("下一页","Next")}</button>
 </div>}
 </section>
}

export function ContractHistory({language,id,receipt,onContract}:{
 language:Language;id:string;receipt?:OperatorReceipt;onContract?:OpenContract;
}){
 const zh=language==="zh", tr=(a:string,b:string)=>zh?a:b;
 const [open,setOpen]=useState(false);
 const [cursor,setCursor]=useState<{trail:number[]; binding?:string}>({trail:[]});
 const {trail,binding}=cursor;
 const offset=trail.at(-1)??0;
 const history=useQuery({queryKey:["operator-history",id,"orders",offset,binding],enabled:open,retry:false,
   refetchOnWindowFocus:false,refetchOnReconnect:false,gcTime:0,
   queryFn:async()=>orderPage(await operatorHistory(id,"orders",offset),id,offset,binding)});
 const result=history.data;
 const page=result?.page;
 const metrics=result?.metrics;
 const scope=page?.order_scope==="LIVE_CONTRACT"?tr("合同","Contract")+" "+page.contract_id:
   page?.order_scope==="LIVE_MANUAL_BOOK"?tr("手动分账","Manual book"):
   page?.order_scope==="LIVE_STRATEGY"?tr("策略","Strategy"):tr("范围未核实","Scope unverified");
 function restart(){
   if(binding)setCursor({trail:[]});
   else void history.refetch();
 }
 return <details onToggle={e=>setOpen(e.currentTarget.open)}>
   <summary>{tr("订单历史","Order history")}</summary>
   {open&&<>
     <button className="ghost" disabled={history.isFetching} onClick={restart}>{tr("刷新记录","Refresh history")}</button>
     {history.isFetching?<p role="status">{tr("正在核实…","Loading…")}</p>:
       history.isError||!page?<p role="alert">{tr("无法核实合同记录，订单状态未知。","Could not verify this contract’s order history.")}</p>:
       result.changed?<p role="alert">{tr("日志或合同范围已变化。请刷新记录，从第一页重新核对。","Journal or contract scope changed. Refresh history to restart from the first page.")}</p>:
       <div key={offset}>
         {page.source==="journal"&&<details>
           <summary style={{overflowWrap:"anywhere"}}>{scope} · {tr("日志持久化位置","Journal prefix")} {txt(page.durable_prefix)}
             {page.observed_at_ns!=null&&<> · {time(page.observed_at_ns)} UTC</>}</summary>
           <p className="small" style={{overflowWrap:"anywhere"}}>{txt(page.source)} · {txt(page.coverage)} · {txt(page.journal_stream)} · {txt(page.durable_digest)}</p>
         </details>}
         <p><strong>{tr("本页订单","Orders on this page")} {page.data.length}</strong> · {tr("第 ","Page ")}{trail.length+1}{zh?" 页":""}</p>
         {metrics?<div>
           <strong>{tr("全部页面","All pages")} · {tr("订单","Orders")} {txt(metrics.orders)} · {tr("成交","Fills")} {txt(metrics.fills)}</strong>
           <p>{tr("责任未结","Unresolved")} {txt(metrics.unresolved_orders)} · {tr("待核对","Unknown")} {txt(metrics.unknown_orders)}
             {" · "}{tr("失败","Failed")} {txt(metrics.failed_orders)} · {tr("部分成交","Partially filled")} {txt(metrics.partially_filled_orders)}</p>
         </div>:<p>{tr("全量统计不可用。","All-page totals unavailable.")}</p>}
         {page.data.length?<Orders rows={page.data} language={language} contract={result.binding ? id : undefined}
           historyTargets={receipt && onContract && result.binding ? perpetualHistoryTargets(page,receipt) : undefined}
           onContract={onContract} onChanged={()=>void history.refetch()}/>:
           <p>{metrics?.orders===0?tr("此范围内没有订单。","No orders in this scope."):
             tr("本页未返回订单，无法确认完整历史为空。","No orders returned on this page. Empty history is unverified.")}</p>}
         {page.next_offset!=null&&!result.binding&&<p role="alert">{tr("无法核实日志版本，请刷新记录后再翻页。","Journal revision unavailable. Refresh history before paging.")}</p>}
         <button className="ghost" disabled={!offset} onClick={()=>setCursor({binding,trail:trail.slice(0,-1)})}>{tr("上一页","Previous")}</button>
         <button className="ghost" disabled={page.next_offset==null||!result.binding}
           onClick={()=>page.next_offset!=null&&result.binding&&setCursor({binding:result.binding,trail:[...trail,page.next_offset]})}>{tr("下一页","Next")}</button>
       </div>}
   </>}
 </details>
}

export function Decision({row,language}:{row:Row;language:Language}){
 const d=row.disposition as Row|undefined;
 const code=txt(d?.code==="RISK_RESTRICTED" && row.risk_reason ? row.risk_reason : d?.code);
 const info = d?.disposition === "REJECTED" && refusal({
   state: d.disposition, failure: row.failure ?? {source:"local", stage:"ADMISSION", category:code},
 }, language, label, true);
 if (info) return <span>{label(d?.disposition, language)} · {info.heading}
   {info.category && <small>{info.category}</small>}{info.advice && <small>{info.advice}</small>}</span>;
 return <span>{label(d?.disposition??row.kind,language)}{code!=="—"&&
 <strong> · {language==="zh"?"本地":"Local"} · {label(code,language)} {language==="zh"&&names[code]?"("+code+")":""}</strong>}</span>
}


// Drop pre-submission pages and in-flight reads, including an initial empty read.
// Only mounted views of the submitting account fetch again immediately.
export function refreshSubmittedOrders(client: QueryClient, account: string) {
 return client.resetQueries({
   predicate: ({queryKey: [name, id]}) =>
     id === account && (name === "personal-activity" || name === "local-pending"),
 });
}

export function activityOptions(account:string|null,scope:(string|null)[]) {
 return infiniteQueryOptions({
   queryKey:["personal-activity",account,...scope],
   queryFn:({pageParam})=>personalActivity(account as string,pageParam,25),
   initialPageParam:null as string|null,getNextPageParam:last=>last.next_cursor??undefined,
   enabled:!!account,retry:false,staleTime:3000,
 });
}

export function submissionMessage(status: string, language: Language) {
 const zh = language === "zh";
 switch (status) {
   case "PERSONAL_ORDER_RECEIVED":
   case "CONTRACT_COMMITTED":
     return zh ? "已提交，请到「我的订单」或「我的合同」查看进度。" : "Submitted. Check progress in My orders or My contracts.";
   case "AWAITING_JOURNAL":
     return zh ? "本机正在保存请求，请到「我的订单」查看进度，勿重复提交。" : "Saving the request. Check My orders and do not resubmit.";
   case "CHECK_SERVICE_STATUS":
     return zh ? "已请求启动策略，请到「我的合同」核实状态。" : "Strategy start requested. Check status in My contracts.";
   default: return label(status,language);
 }
}

type AccountProps={status?:PersonalAccountStatus;language:Language;account:string|null;scope:(string|null)[];onContract?:OpenContract};
export function AccountActivity(props:AccountProps){
 return <AccountPage key={JSON.stringify([props.account,...props.scope])} {...props}/>;
}

function AccountPage({status,language,account,scope,onContract}:AccountProps){
 const zh=language==="zh",tr=(a:string,b:string)=>zh?a:b;
 const queryClient=useQueryClient();
 const refreshEconomic=useEconomicRefresh();
 function afterChange(){void refreshEconomic();return refresh();}
 const [busy,setBusy]=useState(false);
 const [note,setNote]=useState("");
 const [trail,setTrail]=useState<ActivityCursor[]>([]);
 const [filter,setFilter]=useState(() => window.location.hash === "#/orders/pending" ? pendingFilter : 0);
 useEffect(()=>{
   const selectPending=()=>{if(window.location.hash==="#/orders/pending")setFilter(pendingFilter);};
   window.addEventListener("hashchange",selectPending);
   return ()=>window.removeEventListener("hashchange",selectPending);
 },[]);
 const inbox=filter===pendingFilter;
 const pending=usePendingActivity(account,status,inbox);
 const options=activityOptions(account,scope);
 const cursor=trail.at(-1)?.next_cursor??null;
 const view=useInfiniteQuery({...options,enabled:!!account&&!inbox,...(cursor?{
   queryKey:[...options.queryKey,cursor],initialPageParam:cursor,staleTime:0,gcTime:0,
 }:{})});
 const {changed,requests,orders,unverified,partial,last}=activitySnapshot(view.data?.pages[0],account,trail[0]);
 async function refresh(){
   if(inbox){await pending.refetch();return;}
   setTrail([]);
   await queryClient.resetQueries({queryKey:options.queryKey,exact:true});
 }
  async function withdraw(requestId:string){
    if(busy)return;
    setBusy(true);setNote("");
    try{
      await operatorContract({account:account as string,request_id:requestId,operation:"WITHDRAW"});
      setNote(tr("已请求撤回，正在核对原请求。","Withdrawal requested. Verifying the original request."));
    }catch(e){setNote(tr("撤回结果未确认，请刷新原请求核对，勿重复提交。","Withdrawal unconfirmed. Refresh the original request before retrying. ")+faultMessage(e));}
    finally{setBusy(false);await afterChange();}
 }
 if(!account)return <section className="panel live-account-prompt">
   <h2>{tr("账户订单","Account orders")}</h2>
   <p className="muted">{tr("选择交易账户后，可查看该账户的订单。","Select a trading account to view its orders.")}</p>
 </section>;
 return <section className="panel live-account-orders">
   <div className="toolbar"><h3>{tr("账户订单","Account orders")}</h3>
     <button className="ghost" disabled={view.isFetching||pending.isFetching||busy} onClick={()=>void refresh()}>{tr("刷新","Refresh")}</button></div>
   <OrderFilters filter={filter} select={setFilter} language={language} account/>
   {note&&<p role="alert">{note}</p>}
   {inbox ? pending.isFetching||pending.isPending ? <p role="status">{tr("正在核实…","Checking…")}</p>
     : pending.isError ? <p role="alert">{pending.error.message==="REVISION_CHANGED"?
       tr("账户订单已变化，请刷新后重新核对。","Orders changed. Refresh to review them again."):
       tr("无法核实待核对列表，请刷新重试。","Pending reviews unavailable. Refresh to retry.")}</p>
     : <>
       {pending.data.incomplete&&<p role="alert">{tr("账户恢复核对尚未完成，列表可能不完整。","Account reconciliation is incomplete. Some orders could be missing.")}</p>}
       <Orders key={pending.data.revision} rows={pending.data.orders} accountFilter={filter}
         status={status} language={language} account={account} onContract={onContract}/>
     </>
   : view.isPending?<p>{tr("正在核实…","Checking…")}</p>:view.error?<p role="alert">{tr("无法核实原账户记录，订单状态未知，不能视为无挂单。","Cannot verify this account's records. Order state is unknown; do not assume there are no working orders. ")+faultMessage(view.error)}</p>:view.data?<>
      {changed&&<p role="alert">{tr("账户订单已变化，请刷新以从第一页重新核对。","Orders changed. Refresh to restart from the first page.")}</p>}
      {partial&&<p role="alert">
        {last?.reason==="ACCOUNT_RECONCILIATION_INCOMPLETE"&&tr("账户恢复核对尚未完成。","Account reconciliation is incomplete. ")}
        {tr("订单列表不完整，可能还有其他挂单。","Some orders could be missing, including open orders.")}
        {unverified.size>0&&tr(`${unverified.size} 条请求待核对。`,` Verify ${unverified.size} ${unverified.size===1?"request":"requests"}.`)}
      </p>}
      {orders.length>0?<Orders rows={orders} accountFilter={filter} status={status} language={language} account={account} onContract={onContract} withdraw={withdraw} busy={busy} onChanged={()=>void afterChange()}/>:!partial&&last?.complete===true&&!cursor&&!requests.length?<p className="muted">{tr("暂无订单。","No orders yet.")}</p>:null}
      {!changed&&(cursor||last?.next_cursor)&&<div className="toolbar">
        <button className="ghost" disabled={!cursor||view.isFetching||busy} onClick={()=>setTrail(trail.slice(0,-1))}>{tr("上一页","Previous")}</button>
        <span>{zh?"第 "+(trail.length+1)+" 页":"Page "+(trail.length+1)}</span>
        <button className="ghost" disabled={!last?.next_cursor||view.isFetching||busy} onClick={()=>last&&setTrail([...trail,{revision:last.revision,scope:last.scope,next_cursor:last.next_cursor}])}>{tr("下一页","Next")}</button>
      </div>}
   </>:<p className="muted">{tr("无法判断订单状态。","Order state is unknown.")}</p>}
 </section>;
}
