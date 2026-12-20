import { useEconomicRefresh } from "../../refresh";
import { label as orderLabel, liabilityText, orderProgress } from "./OrderActivity";
import { useEffect, useRef, useState } from "react";
import { operatorContract, submittedContracts, type OperatorOrder, type OperatorReceipt, type OperatorStatus } from "../../api";
import type { Language } from "../../i18n";
import { groupBlocker, inspectRetirements, reviewRetirements, type GroupPhase, type RetirementRow } from "./retirement";

type Operation = "WITHDRAW" | "STOP_STRATEGY" | "REDUCE_ONLY" | "CANCEL" | "CLOSE_AND_STOP" | "EMERGENCY_STOP";
type Confirmation = { operation: Operation; order?: OperatorOrder; origin?:string };
export type OperationDraft = { id:string; operation:Operation; revision:string; order?:string; order_revision?:string; origin:string };

export function ContractManagement({ language, submitted, draft }: { language: Language; submitted?: string; draft?:OperationDraft }) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const refreshEconomic = useEconomicRefresh();
  const [receipts, setReceipts] = useState<OperatorReceipt[]>();
  const [state, setState] = useState<OperatorStatus>();
  const [selected, setSelected] = useState("");
  const [pending, setPending] = useState<Confirmation>();
  const [tracked, setTracked] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [group, setGroup] = useState<string[]>([]);
  const [checks, setChecks] = useState<RetirementRow[]>([]);
  const [review, setReview] = useState<{ execute: NonNullable<ReturnType<typeof reviewRetirements>> }>();
  const [notice, setNotice] = useState("");
  const running = useRef<AbortController | null>(null);
  useEffect(() => () => running.current?.abort(), []);
  useEffect(() => {
    if (!draft) return;
    let current=true;
    setBusy(true);setSelected(draft.id);
    // Loading an Agent draft can only read. Reuse the personal review controls
    // and bind the exact revision again when the user confirms.
    const req:Record<string,string>={id:draft.id,operation:"STATUS"};
    if(draft.operation==="CANCEL" && draft.order) req.order=draft.order;
    operatorContract(req).then(row=>{
      if(!current)return;
      const order=row.orders?.find(o=>o.id===draft.order);
      if(row.id!==draft.id || row.revision!==draft.revision || row.stopped ||
        (draft.operation==="CANCEL" && (!order || !orderProgress(order,language==="zh").canCancel || order.revision!==draft.order_revision)) ||
        (draft.operation==="REDUCE_ONLY" && row.reducing) ||
        (draft.operation==="CLOSE_AND_STOP" && (!row.exit_supported || row.draining || !row.lease_active)) ||
        (!row.restored && draft.operation!=="EMERGENCY_STOP")) {
        setError(t("提案已失效或操作不可用，请重新核对合同。","Stale or unavailable proposal. Check the contract again."));return;
      }
      setState(row);
      setPending({operation:draft.operation,origin:draft.origin,order:draft.operation==="CANCEL"?order:undefined});
    }).catch(()=>{if(current)setError(t("无法核对提案，未执行。","Cannot verify the proposal. No action taken."));})
      .finally(()=>{if(current)setBusy(false);});
    return ()=>{current=false;};
  },[draft]);
  const phases: Record<GroupPhase, string> = {
    CHECK: t("复核授权和合同版本", "Recheck grants and revisions"),
    REDUCE: t("限制新增仓位", "Restrict new exposure"),
    DURABLE: t("核对限制已持久化", "Check durable restrictions"),
    EXIT: t("请求合同退场", "Request approved exit"),
  };
  function clearGroupView() {
    setChecks([]); setNotice(""); setReview(undefined);
  }
  async function inspectGroup(preview: boolean) {
    if (busy || group.length < 2) return;
    setBusy(true); setPending(undefined); setError(""); clearGroupView();
    setState(undefined); setSelected(""); setTracked("");
    try {
      const rows = await inspectRetirements(group, operatorContract);
      setChecks(rows);
      if (preview) {
        const execute = reviewRetirements(rows);
        if (execute) setReview({ execute });
        else {
          const blocker = groupBlocker(rows);
          if (blocker === "DONE") setNotice(t("所选合同均已进入退场流程。", "All selected exits have already started."));
          else setError(t("无法联合退场。请核对合同绑定、退场规则、授权及账户状态。未提交任何请求。 ",
            "Cannot start group exit. Check bindings, exit rules, grants and account evidence. No changes requested. ") + blocker);
        }
      }
    } finally { setBusy(false); }
  }
  async function confirmGroup() {
    if (!review || busy || running.current) return;
    const controller = new AbortController();
    running.current = controller;
    setBusy(true); setReview(undefined); setError(""); setChecks([]);
    try {
      const result = await review.execute(operatorContract, (phase, id) =>
        setNotice(phases[phase] + " · " + id.slice(0,10)), controller.signal);
      setNotice(t("已收到退场请求回执 ", "Exit requests acknowledged ") + result.requested.length +
        t(" 份。成交和停止状态请以最新核对为准。", ". Refresh to verify fills and stops."));
      if (result.failed) setError(phases[result.failed.phase] + " · " + result.failed.id +
        t(" 未确认，已中断后续请求。原有限制仍保留。请先核对各合同，勿盲目重发。",
          " unconfirmed. Further requests stopped. Existing restrictions remain. Reconcile each contract before proceeding."));
      if (!controller.signal.aborted) setChecks(await inspectRetirements(group, operatorContract));
    } finally { void refreshEconomic(); running.current = null; setBusy(false); }
  }
  const labels: Record<Operation, string> = {
    WITHDRAW: t("撤回请求","Withdraw request"),
    STOP_STRATEGY: t("停止此策略", "Stop this strategy"),
    REDUCE_ONLY: t("停止开仓", "Stop opening"),
    CLOSE_AND_STOP: t("平仓并停止", "Exit and stop"),
    EMERGENCY_STOP: t("紧急停止整个账户发送", "Emergency account stop"),
    CANCEL: t("撤销此单", "Cancel this order"),
  };
  const explanations: Record<Operation, string> = {
    WITHDRAW: t("仅在发送前撤回。以服务核对结果为准。","Withdraw only before dispatch. Check the resulting service status."),
    STOP_STRATEGY: t("只停止此策略的发送。挂单仍可能成交，持仓保留。","Stop sends for this strategy. Working orders and positions remain."),
    REDUCE_ONLY: t("继续执行原有退场规则。已发挂单可能成交。此合同无法在这里恢复开仓。", "Existing exit rules continue. Working orders can still fill. This contract cannot reopen here."),
    CLOSE_AND_STOP: t("按已批准的减仓规则退场，永续空头可能买入平仓。挂单仍可能成交，请逐笔处理。超时或次数用尽可能留仓。", "Use approved reduction rules. Shorts close with buys. Check working orders individually. Exposure can remain at the time or attempt limit."),
    EMERGENCY_STOP: t("立即停止发送，包括新的保护单和撤单。已有挂单、持仓及对账保留。", "Halt sends including new protective orders and cancellations. Working orders, positions and reconciliation remain."),
    CANCEL: t("只撤销选中订单的未成交部分。撤单期间仍可能成交。", "Request cancellation of the selected remainder only. Fills can still arrive."),
  };
  async function refresh(id: string, change?: Confirmation) {
    if (busy) return;
    setBusy(true); setPending(undefined); setError(""); setSelected(id);
    clearGroupView();
    const order = change?.order?.id ?? (selected === id ? tracked : "");
    setTracked(order);
    const operation = change?.operation ?? "STATUS";
    const req: Record<string,string> = { id, operation };
    if (change && (operation !== "EMERGENCY_STOP" || change.origin)) req.revision = state!.revision;
    if (order && (operation === "STATUS" || operation === "CANCEL")) req.order = order;
    if (change?.order) req.order_revision = change.order.revision;
    setState(undefined);
    try {
      if (!id) { setGroup([]); setReceipts(await submittedContracts()); return; }
      const next = await operatorContract(req);
      if (next.id !== id) throw new Error("Contract mismatch");
      setState(next);
    } catch (e) {
      setError(t("当前状态未知。请刷新原合同核对，勿重复提交。", "Status unknown. Refresh the original contract before taking further action.") + " " + String(e));
    } finally { if (change) void refreshEconomic(); setBusy(false); }
  }
  // Personal account activation and personal order receipts belong to Accounts
  // and Activity respectively. Keep the original receipt store intact for
  // history lookup and old deep links; only this strategy contract list excludes them.
  const strategyReceipts=(receipts??[]).filter(r=>!["personal-account","personal-order"].includes(r.strategy));
  return <section className="panel">
    <h3>{t("我的实盘合同", "My Live contracts")}</h3>
    <button disabled={busy} onClick={() => refresh("")}>{t("查看已提交合同", "View submissions")}</button>{" "}
    {submitted && <button disabled={busy} onClick={() => refresh(submitted)}>{t("查看刚提交的合同", "Inspect latest submission")}</button>}
    {receipts && strategyReceipts.length === 0 && <p>{t("暂无策略合同。", "No strategy contracts yet.")}</p>}
    {strategyReceipts.map(r => <div key={r.id}>
      {strategyReceipts.length > 1 && <input type="checkbox" checked={group.includes(r.id)}
        aria-label={t("核对合同 ", "Check contract ") + r.strategy + " " + r.id}
        disabled={busy || (!group.includes(r.id) && group.length >= 16)}
        onChange={e => {
          setPending(undefined); clearGroupView(); setError("");
          setGroup(e.target.checked ? [...group, r.id] : group.filter(id => id !== r.id));
        }} />}
      <button disabled={busy} onClick={() => refresh(r.id)}>{r.strategy} · {r.id.slice(0,10)} · {new Date(r.submitted*1000).toLocaleString()}</button>{" "}
      <small>{t("初始回执", "Initial receipt")} {r.receipt}</small>
      {(error && selected===r.id) && <button disabled={busy} onClick={async()=>{
        setBusy(true); setError(""); setState(undefined); setPending(undefined);
        try {
          const row=await operatorContract({id:r.id,operation:"RESUME_OWNER"});
          if(row.id===r.id)setState(row);
        } catch(e){setError(String(e));} finally{void refreshEconomic();setBusy(false);}
      }}>{t("重新连接并恢复原服务","Reconnect and restore service")}</button>}
    </div>)}
    {strategyReceipts.length > 1 && <p>
      <button disabled={busy || group.length < 2} onClick={() => inspectGroup(false)}>
        {t("核对所选退场状态", "Check selected exits")} ({group.length})
      </button>{" "}
      <button disabled={busy || group.length < 2} onClick={() => inspectGroup(true)}>
        {t("预览联合平仓并停止", "Review group exit and stop")}
      </button>{" "}
      <small>{t("可选 2–16 份。预览仅读取状态。", "Select 2–16 contracts. Preview only reads status.")}</small>
    </p>}
    {notice && <p role="status">{notice}</p>}
    {busy && running.current && <button onClick={() => running.current?.abort()}>
      {t("中断后续请求（已提交的继续执行）", "Interrupt remaining requests (submitted actions continue)")}
    </button>}
    {checks.length > 0 && <>
      <p role="status">{t("各自快照中退场已核清", "Exits verified at their respective snapshots")} {checks.filter(r => r.verified).length} / {checks.length}</p>
      <table>
        <thead><tr><th>{t("合同","Contract")}</th><th>{t("快照","Snapshot")}</th><th>{t("持仓数","Positions")}</th>
          <th>{t("订单 / 责任","Orders / liabilities")}</th><th>{t("退场","Exit")}</th></tr></thead>
        <tbody>{checks.map(({id, row, verified}) => <tr key={id}>
          <td><button disabled={busy} onClick={() => refresh(id)}>{row?.strategy} · {id.slice(0,10)}</button>
            {row && <div>{row.account} · {row.venue} · {row.instrument} · {row.outcome}</div>}
            {review && row && <small>{row.contract} · {row.expires_at}</small>}</td>
          <td>{row ? new Date(Number(row.observed_at_ns) / 1e6).toLocaleString() : "—"}</td>
          <td>{row?.position_count ?? "—"}{row?.positions?.map((p,i) =>
            <div key={i}>{p.instrument ?? p.asset} {p.side} {p.quantity}</div>)}</td>
          <td>{row ? row.orders_state + " / " + row.economic_state : t("未知", "Unknown")}</td>
          <td>{verified ? t("已核清", "Verified") : !row ? t("状态未知","Status unknown") :
            row.stopped ? t("已停发，未核清", "Stopped, unverified") :
            row.draining ? row.exit_phase : row.reducing ? t("只减仓", "Reducing only") : t("运行中", "Running")}
            {row?.reducing && !row.reduction_durable && <div>{t("限制待持久化", "Awaiting persistence")}</div>}
            {review && row && <div>{row.draining ? t("跳过，已在退场", "Skip existing exit") :
              row.handoff_protection ? t("撤保护单后退场", "Hand off protection") : labels.CLOSE_AND_STOP}</div>}</td>
        </tr>)}</tbody>
      </table>
      {review && <div role="group">
        <strong>{t("联合平仓并停止", "Group exit and stop")} · {checks.filter(r => !r.row?.draining).length}</strong>
        <p>{t("先逐份停止开仓并核对日志，再按各自已批准的规则请求退场。各服务独立执行，可能部分成功。已生效的限制无法在这里撤回。请保持页面打开。",
          "Block opening on each contract, verify persistence, then request approved exits separately. Partial completion is possible. Restrictions cannot be reversed here. Keep this page open.")}</p>
        <p>{explanations.CLOSE_AND_STOP}</p>
        {checks.some(r => !r.row?.draining && r.row?.handoff_protection) && <p role="alert">
          {t("标记为撤保护单的合同会请求撤销可识别的保护单和减仓单。中断可能使余仓失去保护。",
            "Marked contracts request cancellation of protection and reduction orders. Interruption can leave residual positions unprotected.")}
        </p>}
        <button disabled={busy} onClick={confirmGroup}>{t("确认联合平仓并停止", "Confirm group exit and stop")}</button>{" "}
        <button disabled={busy} onClick={() => setReview(undefined)}>{t("返回", "Back")}</button>
      </div>}
    </>}
    {selected && <button disabled={busy} onClick={() => refresh(selected)}>{t("刷新合同状态", "Refresh contract")}</button>}
    {busy && <p role="status">{t("正在核对…", "Checking…")}</p>}
    {error && <p role="alert">{error}</p>}
    {state && <>
      <h4>{state.account} · {state.strategy} · {state.venue} {state.outcome}</h4>
      <details><summary>{t("提供给 Agent 的操作引用","Action references to share with an Agent")}</summary>
        <p>{t("只复制需要的引用。分享引用不会授权执行。","Share only the needed references. No execution authority is granted.")}</p>
        <code style={{overflowWrap:"anywhere"}}>{JSON.stringify({id:state.id,revision:state.revision})}</code>
        {state.orders?.filter(o=>orderProgress(o,language==="zh").canCancel).map(o=><p key={o.id} style={{overflowWrap:"anywhere"}}>{o.side} · {o.price} <code>{JSON.stringify({order:o.id,order_revision:o.revision})}</code></p>)}
      </details>
      <p>{state.instrument} · {t("授权截止", "Authorized until")} {state.expires_at}</p>
      {state.personal ? <section role="status">
        <p>{t("个人请求","Personal request")} <code>{state.personal.request_id}</code></p>
        <strong>{state.personal.liability==="SETTLEMENT_PENDING"?t("订单终态已确认，结算待补证","Order closed. Settlement evidence pending"):
          state.personal.liability==="BOOK_SETTLEMENT_DUE"?t("所属分账有待结算欠款，请核对","Outstanding balance due on this book"):
          state.personal.liability==="FEE_PENDING"?t("结算费用待补证","Settlement fees pending"):
          ["POSSIBLY_SENT","HANDED_OFF"].includes(state.personal.write)?t("送达未知，核对前请勿重发","Delivery unknown. Do not resubmit."):
          state.personal.request==="EXPIRED"?t("请求已过期","Request expired"):
          state.personal.request==="WITHDRAWN"?t("请求已撤回","Request withdrawn"):
          state.personal.order==="PARTIALLY_FILLED"?t("部分成交","Partially filled"):
          state.personal.request==="WAITING"?t("已接收，等待核对","Received. Waiting for verification"):
          state.personal.order==="INSTALLED"?t("已登记，等待发送","Registered. Waiting for dispatch"):
          state.personal.request==="REJECTED"?t("准入拒绝","Admission refused"):
          state.personal.order==="REJECTED"?t("场所拒绝","Venue rejected"):
          state.personal.write==="CONFIRMED"?t("已发送","Sent"):state.personal.request}</strong>
        <p>{state.personal.phase} · {state.personal.reason==="AWAITING_ACCOUNT_SYNC"?t("账户同步中","Account sync in progress"):orderLabel(state.personal.reason,language)} · {orderLabel(state.personal.order,language)}</p>
        {state.personal.detail != null && <p>{JSON.stringify(state.personal.detail)}</p>}
        <p>{t("写出","Dispatch")} {state.personal.write} · {t("未决责任","Liabilities")} {liabilityText(state.personal.liability,language==="zh")} · Journal {state.personal.journal_sequence ?? "—"}</p>
        {state.personal.withdraw && <button disabled={busy} onClick={()=>setPending({operation:"WITHDRAW"})}>{labels.WITHDRAW}</button>}
        <button disabled={busy} onClick={()=>refresh(state.id)}>{t("核对原请求","Refresh request")}</button>
      </section> : <>
      {state.restored && state.ticket_wait && <p role="status">{orderLabel(state.ticket_wait, language)} · {t("本请求尚未发送，请勿重复提交","This request has not been sent. Do not resubmit.")}</p>}
      <p>{t("快照", "Snapshot")} {new Date(Number(state.observed_at_ns)/1e6).toLocaleString()} · {state.send_control} · {state.lease_active ? t("授权有效","Lease active") : t("无有效发送租约","No active lease")}</p>
      <p>{state.stopped ? t("发送已停止", "Sending stopped") : state.draining ? t("退场中", "Winding down") : state.reducing ? t("已停止开仓","Reducing only") : t("按合同运行","Contract policy")}
        {state.draining && " · " + state.exit_phase + " · " + t("已尝试 ", "Attempts ") + state.attempts}
        {state.stopped && state.stop_durable !== true && t(" · 停止持久化未确认"," · Stop persistence unconfirmed")}
        {state.reducing && !state.reduction_durable && t(" · 限制持久化未确认", " · Restriction persistence unconfirmed")}
      </p>
      <p>{t("订单", "Orders")} {state.orders_state} · {t("未决责任", "Liabilities")} {state.economic_state} · UNKNOWN {state.unknown_count} · Journal {state.durable_prefix}{state.journal_blocked && t("（受阻）"," (blocked)")}</p>
      {!state.restored && <p role="alert">{t("账本尚未恢复，持仓与订单未知。","Restoration incomplete. Positions and orders unknown.")}</p>}
      {state.draining && <p>{state.retirement_verified === true
        ? t("本次快照已核清退场。","Exit verified at this snapshot.")
        : t("退场尚未核清，请核对持仓、成交和账本。","Exit unverified. Check holdings, fills and journal.")}</p>}
      {state.restored && <p>{t("持仓", "Positions")} {state.position_count ?? t("未知", "Unknown")}</p>}
      {state.positions?.map((p,i) => <div key={i}>{p.instrument ?? p.asset} · {p.side} {p.quantity}
        {p.margin !== undefined && <> · {t("保证金", "Margin")} {p.margin}</>}</div>)}
      {state.balances?.map(b => <div key={b.asset}>{b.asset} · {t("可用", "Free")} {b.free} · {t("预留", "Reserved")} {b.reserved} · {t("待补", "Due")} {b.settlement_due ?? "0"}</div>)}
      <p>
        {state.continuous && <button disabled={busy || !state.restored || state.stopped} onClick={() => setPending({operation:"STOP_STRATEGY"})}>{labels.STOP_STRATEGY}</button>}
        <button disabled={busy || state.additional_book || !state.restored || state.reducing || state.stopped} onClick={() => setPending({operation:"REDUCE_ONLY"})}>{labels.REDUCE_ONLY}</button>{" "}
        <button disabled={busy || !state.exit_supported || !state.restored || !state.lease_active || state.draining || state.stopped} onClick={() => setPending({operation:"CLOSE_AND_STOP"})}>{labels.CLOSE_AND_STOP}</button>{" "}
        <button disabled={busy || (state.stopped && state.stop_durable === true)} onClick={() => setPending({operation:"EMERGENCY_STOP"})}>{labels.EMERGENCY_STOP}</button>
      </p>
      {!state.exit_supported && <small>{t("合同未批准退场流程，不自动卖出。", "No managed exit approved. No automatic liquidation.")}</small>}
      </>}
      {state.orders?.map(o => {
        const {progress,canCancel}=orderProgress(o,language==="zh");
        return <div key={o.id} style={{overflowWrap:"anywhere"}}>
        <p>{o.side} {o.order_type} {o.time_in_force} {o.position_side} {o.reduce_only && t("只减仓","Reduce only")} · {o.price} · {t("已成交", "Filled")} {o.filled}{o.quantity !== null && " / " + o.quantity} · {orderLabel(o.state,language)}</p>
        {progress && <p>{progress}</p>}
        <p>{liabilityText(o.liability,language==="zh")} · {t("预留资金 / 数量","Reserved cash / quantity")} {o.reserved_cash??"—"} / {o.reserved_qty??"—"} · {t("单独预留手续费","Separate fee hold")} {o.reserved_fee??"—"} · {t("已释放","Released")} {o.released??"—"}</p>
        <code>{o.id}</code>{" "}
        {canCancel && <button disabled={busy} onClick={() => setPending({operation:"CANCEL", order:o})}>{labels.CANCEL}</button>}
      </div>})}
      {state.truncated && <p>{t("仅展示部分订单。","Partial order list.")}</p>}
      {pending && <div role="group">
        {pending.origin&&<p>{t("Agent 变更提案，确认前不会执行","Agent proposal awaiting your confirmation")} · <bdi>{pending.origin}</bdi></p>}
        <strong>{labels[pending.operation]} · {state.account} · {state.strategy}</strong>
        {pending.order && <p>{pending.order.side} · {pending.order.price} · {pending.order.id}</p>}
        <p>{explanations[pending.operation]}</p>
        {pending.operation === "CLOSE_AND_STOP" && state.handoff_protection &&
          <p role="alert">{t("将请求撤销可识别的保护单和减仓挂单，核对余额后再按合同退场。撤单后本机中断可能导致持仓失去保护。","Eligible protection and reduction orders will be canceled before local exit. An interruption can leave residual positions unprotected.")}</p>}
        <button disabled={busy} onClick={() => refresh(state.id, pending)}>{t("确认", "Confirm")} {labels[pending.operation]}</button>{" "}
        <button disabled={busy} onClick={() => setPending(undefined)}>{t("返回", "Back")}</button>
      </div>}
    </>}
  </section>;
}
