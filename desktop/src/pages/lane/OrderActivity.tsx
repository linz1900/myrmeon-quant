import { useEconomicRefresh } from "../../refresh";
import {useState} from "react";
import {infiniteQueryOptions, useInfiniteQuery, useQuery, useQueryClient} from "@tanstack/react-query";
import {operatorContract, operatorHistory, personalActivity, submittedContracts, type OperatorOrder} from "../../api";
import type {Language} from "../../i18n";
import {faultMessage} from "../../personalAccounts";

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
const time=(ns:unknown)=>{
 if(!ns)return "—";
 const date=new Date(Number(ns)/1e6);
 return Number.isFinite(date.getTime())?date.toISOString().slice(0,23).replace("T"," "):"—";
};
export function label(key:unknown,lang:Language){
 const value=txt(key);
 return lang==="zh"?names[value]??value:value.replaceAll("_"," ").toLowerCase();
}

export function liabilityText(value:unknown,zh:boolean){
  switch(value){
    case "NONE":return zh?"本单无剩余预留或待补成交":"No remaining order hold or missing fills";
    case "BOOK_SETTLEMENT_DUE":return zh?"所属分账有待结算欠款，请核对":"Outstanding balance due on this book";
    case "SETTLEMENT_PENDING":return zh?"待结算，仍需核对":"Settlement pending";
    case "FEE_PENDING":return zh?"结算费用待补证":"Settlement fees pending";
    case "PARTIAL_AND_RESERVED":return zh?"部分成交，仍有预留":"Partial fill, funds still reserved";
    case "RESERVED":return zh?"资金仍预留":"Funds reserved";
    default:return zh?"结算状态待核对":"Settlement unverified";
  }
}

function cancelText(value:string,zh:boolean){
  switch(value){
    case "PENDING":case "CANCEL_REQUESTED":return zh?"撤单已申请":"Cancellation requested";
    case "CANCEL_WRITER_STARTED":return zh?"正在发送撤单":"Sending cancellation";
    case "CANCEL_HANDED_OFF":return zh?"撤单已交付发送":"Cancellation handed off";
    case "CANCEL_POSSIBLY_SENT":return zh?"撤单可能已发送，结果待核对":"Cancellation possibly sent, outcome unknown";
    case "CANCEL_PROVEN_NOT_SENT":return zh?"撤单确认未发送":"Cancellation confirmed unsent";
    default:return zh?"撤单状态待核对":"Cancellation unverified";
  }
}

export function orderProgress(o:Row, zh:boolean) {
  const cancel=String(o.cancel_state??o.cancel_transport??(o.cancel_attempt?"PENDING":""));
  const unresolvedCancel=!!cancel && cancel!=="CANCEL_PROVEN_NOT_SENT";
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
  async function check(confirm=false){
    if(busy)return;
    if(!confirm)setPending(undefined);
    setBusy(true);setNote("");
    try{
      if(native){
        if(confirm){
          if(!pending || pending.row.id!==order || pending.revision!==revision || nativeRow?.cancelable!==true){
            setPending(undefined);
            setNote(zh?"订单已变化，请重新核对。":"Order changed. Review it again.");
            onChanged?.();
            return;
          }
          setPending(undefined);
          try{
            await operatorContract({account:account!,request_id:requestId!,operation:"CANCEL",order,order_revision:pending.revision});
            setNote(zh?"正在核对撤单结果，请以原订单终态为准。":"Checking cancellation. Verify the final order state.");
          }catch{
            setNote(zh?"撤单结果未知，请核对原订单，勿重复提交。":"Cancellation outcome unknown. Verify the original order before retrying.");
          }finally{onChanged?.();}
        }else if(nativeRow?.cancelable===true && nativeRow.id===order && revision && nativeRow.revision===revision){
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
   finally{if(!native && confirm && pending)onChanged?.();setBusy(false);}
 }
 return <div>{pending?<><p>{pending.row.instrument} · {pending.row.side} @ {pending.row.price} · {zh?"已成交":"Filled"} {pending.row.filled}</p>
 <p>{zh?"仅撤销此单未成交部分。撤单期间仍可能成交。":"Cancel only the remainder. Fills can still arrive."}</p>
 <button disabled={busy} onClick={()=>check(true)}>{zh?"确认撤销剩余订单":"Confirm cancellation"}</button>
 <button className="ghost" onClick={()=>setPending(undefined)}>{zh?"返回":"Back"}</button></>:
 <button className="ghost" disabled={busy} onClick={()=>check()}>{zh?"核对并撤单":"Review cancellation"}</button>}
 <span role="status">{note}</span></div>
}

export function Orders({rows,language,contract,onChanged,account}:{rows:Row[];language:Language;contract?:string;onChanged?:()=>void;account?:string}){
 const zh=language==="zh", tr=(a:string,b:string)=>zh?a:b;
 const [filter,setFilter]=useState(0);
 const [open,setOpen]=useState("");
 const filters:[string,string[]][]=[
  [tr("全部","All"),[]],[tr("挂单 / 已受理","Working / accepted"),["ACKED"]],[tr("部分成交","Partial"),["PARTIALLY_FILLED"]],
  [tr("已成交","Filled"),["FILLED"]],[tr("已撤销","Canceled"),["CANCELED"]],
  [tr("失败","Failed"),["PROVEN_NOT_SENT","REJECTED"]],[tr("待核对","Unknown"),["UNKNOWN"]],
  [tr("等待确认","Pending"),["INSTALLED","SENT"]],[tr("已过期","Expired"),["EXPIRED"]]];
 const visible=rows.filter(o=>!filter||filters[filter][1].includes(String(o.state)));
 return <section className="order-activity">
 <div className="toolbar"><span>{tr("本页筛选","Filter page")}</span>{filters.map(([name],i)=><button key={i} className="ghost" aria-pressed={filter===i} onClick={()=>setFilter(i)}>{name}</button>)}</div>
 <p className="muted small">{tr("按最后记录显示。已受理不保证仍在挂单。未生成订单的本地拒绝请看决策记录。","Last recorded status. Acceptance does not prove a working order. See Decisions for local refusals before order creation.")}</p>
 {visible.map((o,i)=>{
 const id=String(o.id??o.logical_order_id??""), k=id||String(i), state=String(o.state);
 const failure=o.failure as Row|undefined;
 const budget=(o.buy_budget as Row)?.total_pusd??(o.quote_budget as Row)?.total;
 const terms=o.native_order as Row|undefined;
 const {terminal,unresolvedCancel,progress,canCancel}=orderProgress(o,zh);
 const resting=state==="ACKED" && !!o.venue_order_id && !unresolvedCancel &&
   ["GTC","GTD"].includes(String(terms?.time_in_force??terms?.order_type)) &&
   ["LIMIT","LIMIT_MAKER","GTC","GTD"].includes(String(terms?.order_type)) &&
   String(o.filled_qty)==="0";
 const failed=["REJECTED","PROVEN_NOT_SENT"].includes(state);
 const events=(Array.isArray(o.timeline)?o.timeline:[]) as Row[];
 const source=failure?.source==="local"||state==="PROVEN_NOT_SENT"?tr("本地","Local"):txt(failure?.source??o.venue);
 return <article key={k}>
 <button className="order-line" aria-expanded={open===k} onClick={()=>setOpen(open===k?"":k)}>
 <span><strong>{txt(o.instrument)}</strong><small>{time(o.created_logical_ns)} UTC</small></span>
 <span>{label(o.side,language)} @ {txt(o.price)}<small>{tr("费用","Fees")} {txt(o.fees)}</small></span>
 <span>{tr("已成交","Filled")} {txt(o.filled_qty)}{budget==null?" / "+txt(o.qty):""}<small>{budget!=null?tr("预算 ","Budget ")+txt(budget):tr("委托数量 ","Ordered ")+txt(o.qty)}</small></span>
 <span data-state={state}>{resting?tr("挂单中","Working"):label(state,language)}
 {progress&&<small>{progress}</small>}
 {o.liability!=null&&<small>{liabilityText(o.liability,zh)}</small>}
 {failed&&<small>{source} · {!!failure?.category&&failure.category!=="UNKNOWN"?label(failure.category,language):tr("原因未确认","Unspecified")}</small>}</span>
 <span>{open===k?"−":"+"}</span></button>
 {open===k&&<div className="order-detail">
 <p>{tr("订单","Order")} · {id||"—"} {!!failure?.code&&failure.code!=="NONE"?" · "+(failure.source==="polymarket"?"HTTP ":"")+txt(failure.code):""}</p>
 {progress&&<p>{progress}{!terminal&&unresolvedCancel&&tr("。撤单期间仍可能成交，请勿重复提交。",". Fills can still arrive. Do not resubmit.")}</p>}
 <p>{liabilityText(o.liability,zh)}</p>
 <p>{tr("预留资金 / 数量","Reserved cash / quantity")} · {txt(o.reserved_cash)} / {txt(o.reserved_qty)} · {tr("单独预留手续费","Separate fee hold")} {txt(o.reserved_fee)} · {tr("已释放","Released")} {txt(o.released)}</p>
 {events.length===0?<p>{tr("此记录没有逐笔时间线","Timeline unavailable for this record")}</p>:events.map((e,j)=><div key={j}>
 {j===1&&Number(o.omitted_events)>0&&<p>… {txt(o.omitted_events)} {tr("条中间事件已折叠","intermediate events omitted")}</p>}
 <time>{time(e.time_ns)} UTC</time> · {label(e.stage,language)} {e.report_kind?label(e.report_kind,language):""} {e.qty?txt(e.qty)+" @ "+txt(e.price)+" · "+txt(e.fee)+" "+txt(e.fee_asset):""}</div>)}
 {(()=>{
   if(terminal||unresolvedCancel||state==="UNKNOWN")return null;
   const receipt=typeof o._receipt_id==="string"?o._receipt_id:contract;
   const requestId=typeof o._request_id==="string"?o._request_id:undefined;
   if(account && requestId && canCancel && typeof o.revision==="string" && o.revision)
     return <Cancel key={o.revision} account={account} requestId={requestId} revision={o.revision}
       nativeRow={o} order={id} zh={zh} onChanged={onChanged}/>;
   if(account)return null;
   return receipt&&/^[a-f0-9]{64}$/.test(id)&&["SENT","ACKED","PARTIALLY_FILLED"].includes(state)&&<Cancel id={receipt} order={id} zh={zh} onChanged={onChanged}/>;
 })()}
 </div>}</article>})}
 {!visible.length&&<p>{tr("本页没有匹配订单","No matching orders on this page")}</p>}</section>
}

export function PrivateRecords({language,reuse}:{language:Language;reuse?:(id:string)=>void}){
 const zh=language==="zh";
 const [id,setId]=useState("");
 const [offset,setOffset]=useState(0);
 const [section,setSection]=useState("orders");
 const contracts=useQuery({queryKey:["private-receipts"],queryFn:submittedContracts,retry:false});
 const history=useQuery({queryKey:["operator-history",id,section,offset],enabled:!!id,retry:false,
  queryFn:async()=>{const r=await operatorHistory(id,section,offset);if(r.id!==id)throw Error();return r;}});
 return <section className="panel">
 <div className="toolbar"><label>{zh?"手工合同":"Manual contract"} <select value={id} onChange={e=>{setId(e.target.value);setOffset(0);}}>
 <option value="">{zh?"选择已提交合同":"Choose a submitted contract"}</option>
 {contracts.data?.map(c=><option value={c.id} key={c.id}>{c.strategy} · {time(c.submitted*1e9)} · {c.id.slice(0,8)}</option>)}</select></label>
 {id&&<><select value={section} onChange={e=>{setSection(e.target.value);setOffset(0);}}>
 <option value="orders">{zh?"订单":"Orders"}</option><option value="decisions">{zh?"决策记录":"Decisions"}</option></select>
 <button className="ghost" disabled={history.isFetching} onClick={()=>history.refetch()}>{zh?"刷新":"Refresh"}</button>
 {reuse && <button className="ghost" onClick={()=>reuse(id)}>{zh?"复用市场与限额":"Reuse market and limits"}</button>}</>}</div>
 {contracts.isError&&<p>{zh?"请在个人工作台查看手工合同。":"Open the operator workbench for manual contracts."}</p>}
 {id&&(history.isError?<p role="alert">{zh?"无法核实合同记录，订单状态未知。":"Cannot verify history. Order status unknown."}</p>:history.data?<div key={id+section+offset}>
 {section==="orders"?<Orders rows={history.data.data} language={language} contract={id} onChanged={()=>void history.refetch()}/>:history.data.data.map((d,i)=>
 <p key={i}>{time(d.logical_ns)} UTC · <Decision row={d} language={language}/></p>)}
 <button className="ghost" disabled={!offset} onClick={()=>setOffset(offset-25)}>{zh?"上一页":"Previous"}</button>
 <button className="ghost" disabled={history.data.next_offset==null} onClick={()=>setOffset(history.data.next_offset??0)}>{zh?"下一页":"Next"}</button>
 </div>:<p>{zh?"正在核实…":"Checking…"}</p>)}</section>
}

export function Decision({row,language}:{row:Row;language:Language}){
 const d=row.disposition as Row|undefined;
 const code=txt(d?.code==="RISK_RESTRICTED" && row.risk_reason ? row.risk_reason : d?.code);
 return <span>{label(d?.disposition??row.kind,language)}{code!=="—"&&
 <strong> · {language==="zh"?"本地":"Local"} · {label(code,language)} {language==="zh"&&names[code]?"("+code+")":""}</strong>}</span>
}

function activitySnapshot(pages:Awaited<ReturnType<typeof personalActivity>>[], account:string|null){
 const first=pages[0];
 const scopeKeys=["account","environment","venue","product","instrument","risk_domain","mode","writer_instance_id"];
 const missingIdentity=pages.length>1 && (!first?.revision || !first.scope?.writer_instance_id);
 const changed=missingIdentity || pages.some(page=>page.reason==="REVISION_CHANGED" || page.account!==account ||
   page.revision!==first?.revision || scopeKeys.some(key=>page.scope?.[key]!==first?.scope?.[key]));
 // A revision or writer change invalidates every old row, including its actions.
 const valid=changed?[]:pages;
 const requests=valid.flatMap(page=>page.requests);
 const unverified=new Set(valid.flatMap(page=>page.unverified));
 for(const row of requests){
   if(row.state==="UNKNOWN" || row.phase==="RECONCILIATION")unverified.add(row.request_id);
 }
 const liabilities=new Map(requests.map(row=>[row.request_id,row.liability]));
 const orders=valid.flatMap(page=>page.orders).map(row=>{
   const requestId=typeof row._request_id==="string"?row._request_id:"";
   const liability=row.liability??liabilities.get(requestId);
   return unverified.has(requestId)
     ? {...row,state:"UNKNOWN",liability,cancelable:false} : {...row,liability};
 });
 const partial=unverified.size>0 || valid.some(page=>!page.complete && page.reason!=="MORE_REQUESTS");
 return {changed,requests,orders,unverified,partial,last:valid[valid.length-1]};
}

export function activityOptions(account:string|null,scope:(string|null)[]) {
 return infiniteQueryOptions({
   queryKey:["personal-activity",account,...scope],
   queryFn:({pageParam})=>personalActivity(account as string,pageParam),
   initialPageParam:null as string|null,getNextPageParam:last=>last.next_cursor??undefined,
   enabled:!!account,retry:false,staleTime:3000,
 });
}

export function AccountActivity({language,account,scope}:{language:Language;account:string|null;scope:(string|null)[]}){
 const zh=language==="zh",tr=(a:string,b:string)=>zh?a:b;
 const queryClient=useQueryClient();
 const refreshEconomic=useEconomicRefresh();
 function afterChange(){void refreshEconomic();return refresh();}
 const [busy,setBusy]=useState(false);
 const [note,setNote]=useState("");
 const view=useInfiniteQuery(activityOptions(account,scope));
 const {changed,requests,orders,unverified,partial,last}=activitySnapshot(view.data?.pages??[],account);
 const hasMore=!changed && view.hasNextPage===true;
 async function refresh(){
   await queryClient.resetQueries({queryKey:activityOptions(account,scope).queryKey,exact:true});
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
 if(!account)return <section className="panel"><p className="muted">{tr("先选择交易账户。","Choose a trading account first.")}</p></section>;
 return <section className="panel">
   <div className="toolbar"><h3>{tr("当前账户的手动订单","Manual orders on this account")}</h3>
     <button className="ghost" disabled={view.isFetching||busy} onClick={()=>void refresh()}>{tr("刷新","Refresh")}</button></div>
   <p className="muted small">{tr("仅列出当前服务记录的个人请求和关联订单。策略订单和交易所其他订单不在此列。撤销只针对原请求或原订单。","Includes personal requests and linked orders from this service. Strategy orders and other exchange orders are excluded. Each cancellation targets the original order.")}</p>
   {note&&<p role="alert">{note}</p>}
   {view.isPending?<p>{tr("正在核实…","Checking…")}</p>:view.error?<p role="alert">{tr("无法核实原账户记录，订单状态未知，不能视为无挂单。","Cannot verify this account's records. Order state is unknown; do not assume there are no working orders. ")+faultMessage(view.error)}</p>:view.data?<>
      {changed&&<p role="alert">{tr("账户订单已变化，请刷新以从第一页重新核对。","Orders changed. Refresh to restart from the first page.")}</p>}
      {last?.observed_at_ns!=null&&<p className="muted small">{tr("服务观察时间","Service observed")} {time(last.observed_at_ns)}</p>}
      {partial&&<p role="alert">{last?.reason==="ACCOUNT_RECONCILIATION_INCOMPLETE"?tr("原账户尚未完成恢复核对，以下不是完整列表，不能据此判断无挂单。","The account has not completed recovery review. This is not a complete list; do not assume there are no working orders."):tr("部分原请求或订单状态仍需核对，以下不是完整列表，不能据此判断无挂单。","Some original requests or order states still need review. This is not a complete list; do not assume there are no working orders.")} {unverified.size?`(${unverified.size})`:""}</p>}
      {requests.map(row=><div key={row.request_id} className="order-line">
        <span><strong>{row.request_id}</strong><small>{unverified.has(row.request_id)?tr("结果未知，请勿重复提交","Outcome unknown. Do not resubmit."):label(row.state,language)}</small></span>
        <span>{label(row.reason,language)}</span>
        <span>{row.state==="AWAITING_JOURNAL"?tr("确认前请勿重复提交","Do not resubmit while confirmation is pending"):
          <>{label(row.write,language)} · {liabilityText(row.liability,zh)}</>}</span>
        {!unverified.has(row.request_id)&&row.available_actions?.includes("WITHDRAW")&&<button className="ghost" disabled={busy} onClick={()=>void withdraw(row.request_id)}>{tr("撤回请求","Withdraw request")}</button>}
      </div>)}
      {orders.length>0?<Orders rows={orders} language={language} account={account} onChanged={()=>void afterChange()}/>:!partial&&last?.complete===true&&!hasMore&&requests.length===0?<p className="muted">{tr("当前服务未记录个人下单请求。","No personal requests recorded by this service.")}</p>:null}
      {hasMore&&<button className="ghost" disabled={view.isFetchingNextPage||busy} onClick={()=>void view.fetchNextPage()}>{view.isFetchingNextPage?tr("正在加载…","Loading…"):tr("加载更多","Load more")}</button>}
   </>:<p className="muted">{tr("无法判断订单状态。","Order state is unknown.")}</p>}
 </section>;
}
