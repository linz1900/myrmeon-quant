import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { fundingConfirm, fundingPreview, type FundingAction, type FundingBook,
  type FundingOperation, type FundingReview, type FundingScope, type FundingView } from "../../fundingApi";
import type { Language } from "../../i18n";
import { FundingForm, fundingInput } from "./FundingForm";
import { FundingFormReview } from "./FundingFormReview";
import "./FundingFlow.css";

type Props = {language:Language; scope:FundingScope; controlled?:boolean; view:FundingView; action:FundingAction; book?:FundingBook;
  strategyId?:string; latest?:FundingOperation | null; stale?:boolean; onClose:()=>void; onRefresh:(row:FundingOperation)=>void; checkReceipt:(id:string)=>Promise<FundingOperation|null|undefined>};

// This bounds the dialog wait only. The writer may already have accepted the
// command. A late reply cannot overwrite a newer lookup or enable a resubmit.
async function waitForReply<T>(reply: Promise<T>): Promise<T> {
  let timer: number | undefined;
  try {
    return await Promise.race([reply, new Promise<never>((_, reject) => {
      timer = window.setTimeout(() => reject(new Error("BRIDGE_TIMEOUT")), 30_000);
    })]);
  } finally {
    window.clearTimeout(timer);
  }
}

function receiptMessage(message:string, t:(zh:string,en:string)=>string) {
  const labels:Record<string,string> = {
    SEND_GATE_CLOSED:t("发送已暂停，请核对停止状态。","Sending is paused. Check the stop status."),
    AWAITING_SEND_GRANT_OR_WORKER:t("等待发送授权或策略进程就绪。","Waiting for send permission or the strategy process."),
    CONTRACT_CHECKED:t("合同预检通过，未启动策略。","Contract checked. Strategy not started."),
    PLAN_ONLY:t("已检查方案，尚未正式预检。","Plan checked. Formal preflight still required."),
    CONTRACT_REGISTERED:t("合同已登记，进程状态待核对。","Contract registered. Check process status separately."),
    ARMED:t("已准备单次执行。","Single execution armed."),
    AWAITING_JOURNAL:t("正在等待持久记录。","Waiting for journal confirmation."),
    NO_ORDER:t("本次决策未下单。","No order was placed for this decision."),
    DECISION_REJECTED:t("单次决策已被拒绝。","Single-execution decision rejected."),
    CONTRACT_WORKER_READY:t("合同已登记，策略进程已就绪。","Contract registered. Strategy process ready."),
    CONTRACT_WORKER_PENDING:t("合同已登记，等待策略进程就绪。","Contract registered. Waiting for the strategy process."),
    CONTRACT_WORKER_FAILED:t("合同已登记，策略进程启动失败。请核对原流程。","Contract registered. Strategy process failed to start. Check the original operation."),
    DECIDED:t("已生成单次决策，成交待核对。","Decision recorded. Check fills separately."),
  };
  if (message.startsWith("ECONOMIC_RECOVERY · "))
    return message.replace("ECONOMIC_RECOVERY",t("经济状态已恢复","Economic recovery complete"))
      .replace("SEND=",t("发送权限=","Send permission="));
  return Object.hasOwn(labels,message) ? labels[message] : message;
}

export function FundingFlow(props: Props) {
  const {scope,action,book,strategyId} = props;
  return <Flow key={JSON.stringify([scope.environment,scope.account_id,action,book?.allocation_id,strategyId])} {...props}/>;
}

function Flow({language, scope, controlled, view, action, book, strategyId, latest, stale, onClose, onRefresh, checkReceipt}: Props) {
  const zh = language === "zh";
  const t = (cn:string,en:string) => zh ? cn : en;
  const title: Record<FundingAction,string> = {
    authorize:t("确认策略资金权限","Confirm funding permissions"), renew:t("调整预算与期限","Budget and expiry"),
    revoke:t("撤销授权","Revoke authorization"), allocate:t("给策略分配本金","Allocate principal"),
    add:t("从 Manual 追加","Add funds from Manual"), split:t("转给其他策略","Transfer to strategies"), return:t("转回 Manual","Return to Manual"),
    exit:t("转回 Manual","Return to Manual"),
    risk_set:t("调整风控阈值","Adjust risk threshold"), risk_disable:t("停用单项风控","Disable risk metric"),
    risk_resume:t("申请恢复","Request resumption"),
    risk_select:t("委派风险保护","Delegated protection"), contract_check:t("检查策略合同","Check strategy contract"),
    paper_recovery:t("申请模拟经济恢复","Request paper recovery"),paper_activate:t("启动持续合同","Activate continuous contract"),
    paper_once:t("运行一次","Run once"),
  };
  const dialog = useRef<HTMLDialogElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const mounted = useRef(false);
  const inFlight = useRef(false);
  const sent = useRef("");
  const [busy,setBusy] = useState<"preview" | "confirm" | "status" | null>(null);
  const [error,setError] = useState("");
  const [review,setReview] = useState<FundingReview>();
  const [reply,setOperation] = useState<FundingOperation>();
  // Only the same scoped receipt can resolve this dialog. A late pending
  // response must not replace a terminal result observed by the page.
  const operation = reply && latest?.operation_id === reply.operation_id && latest.action === action &&
    ["PENDING","UNKNOWN","PARTIAL"].includes(reply.stage) &&
    ["DURABLE","REJECTED","STALE"].includes(latest.stage) ? latest : reply;
  const close = onClose;
  const [expired,setExpired] = useState(false);
  const [initialRevision] = useState(view.revision);
  const receipt = !!operation;
  const allowed = !stale && scope.environment === view.environment && scope.account_id === view.account_id &&
    (!action.startsWith("paper_") || scope.environment === "paper") &&
    (book?.allowed_actions ?? view.allowed_actions).includes(action) && initialRevision === view.revision &&
    !(action === "paper_recovery" && !view.approvals?.length) &&
    !(strategyId && !view.strategies.includes(strategyId) && !book && !(action === "authorize" && !view.strategies.length));
  useLayoutEffect(() => {
    const node = dialog.current!;
    mounted.current = true;
    node.showModal();
    return () => { mounted.current = false; node.close(); };
  },[]);
  useLayoutEffect(() => { heading.current?.focus(); },[review,receipt]);
  useEffect(() => {
    if (!review || receipt) return;
    const timer = window.setTimeout(() => setExpired(true), Math.max(0,review.expires_at_ms - Date.now()));
    return () => window.clearTimeout(timer);
  },[review,receipt]);

  async function run(phase:"preview" | "confirm" | "status", task:()=>Promise<void>, fallback:string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(phase);
    setError("");
    try { await task(); }
    catch (e) {
      const raw = typeof e === "object" && e && "code" in e ? e.code : e;
      const code = typeof raw === "string" && /^[A-Z0-9_]{2,80}$/.test(raw) ? raw : "";
      const reasons: Record<string,string> = {
        FUNDING_PLAN_BLOCKED: action==="renew"
          ? t("未提交。请核对预算与已占额度、账户上限及有效期。过期后必须延长截止时间。","Nothing submitted. Verify budget, commitments, account limit and expiry. Expired permissions require an extension.")
          : ["add","allocate"].includes(action) && limit
          ? t(`未提交。请核对金额是否超过本次上限 ${limit}，以及策略是否在授权范围内。`,
              `Nothing submitted. Check the current limit of ${limit} and the approved strategy list.`)
          : t("未提交。请核对额度、授权范围与未结责任。","Nothing submitted. Check limits, grant scope and outstanding obligations."),
        FUNDING_INPUT_INVALID:t("请检查金额、编号和输入格式。","Check amounts, IDs and input formats."),
        FUNDING_ACTION_DENIED:t("操作权限已变更，请刷新账户。","Permissions changed. Refresh the account."),
        CONTRACT_GRANT_INVALID:t("请核对合同期限和授权有效期。","Check contract and grant expiry."),
        CONTRACT_ARTIFACT_MISMATCH:t("策略制品已变化，请重新检查。","Strategy artifact changed. Run the check again."),
        RISK_NO_CHANGE: action === "risk_resume" ? t("当前没有已触发的保护需要恢复。","No triggered protection to resume.")
          : action === "risk_disable" ? t("这项保护尚未启用。","This metric is already off.") : t("阈值未变化。","Threshold unchanged."),
        RISK_RELAXATION_REFUSED:t("阈值只能收紧。","The limit can only be tightened."),
        RISK_LOCKED_OR_STALE:t("保护记录或估值尚未核实，请刷新账户。","Refresh to verify the policy and valuation."),
        RISK_STATUS_UNAVAILABLE:t("保护状态或估值尚未核实，请刷新。","Refresh to verify the risk status and valuation."),
        RISK_DELEGATION_REQUIRED:t("请核对委派权限。","Check delegated permission.")
      };
      const timeout = code === "BRIDGE_TIMEOUT" || (e instanceof Error && e.message === "BRIDGE_TIMEOUT");
      if (timeout) {
        setError(phase === "preview"
          ? t("预览超时，未提交。请重新预览。","Preview timed out. Nothing submitted. Review again.")
          : t("等待超时，结果待核对。请按原号查询，不要重复提交。","Timed out. Outcome unknown. Check the original operation without resubmitting."));
      } else {
        setError(!sent.current && Object.hasOwn(reasons,code) ? reasons[code] : fallback + (code ? " · " + code : ""));
      }
    } finally {
      inFlight.current = false;
      setBusy(null);
    }
  }

  const limit = action === "add" ? book?.top_up_limit : view.allocatable;
  const fields = {t,view,action,book,strategyId};
  function preview(form:HTMLFormElement) {
    if (!allowed || review || sent.current) return;
    void run("preview", async () => {
      let input;
      try { input = fundingInput(form,fields); }
      catch (e) { if (e instanceof Error) {setError(e.message);return;} throw e; }
      const row = await waitForReply(fundingPreview(scope,input));
      if (row.action !== action || !row.review_id || !row.digest || !(row.expires_at_ms > Date.now())) throw Error();
      setExpired(false);
      setReview(row);
    }, t("预览未通过，请检查输入、权限和账户状态。未提交。","Review failed. Check inputs, permissions and account status. Nothing submitted."));
  }
  function submit(checkOnly:boolean) {
    if (!review || inFlight.current) return;
    const {review_id:id,digest} = review;
    if (!checkOnly) {
      if (!allowed || sent.current || Date.now() >= review.expires_at_ms) return;
      sent.current = id;
      setOperation({operation_id:id,action,stage:"PENDING",command_ids:[]});
    }
    void run(checkOnly ? "status" : "confirm", async () => {
      let result: FundingOperation = {operation_id:id,action,stage:"UNKNOWN",command_ids:[]};
      try {
        const row = await waitForReply(checkOnly ? checkReceipt(id) : fundingConfirm(scope,id,digest));
        if (!row || row.operation_id !== id || row.action !== action) throw Error();
        result = row;
        setOperation(row);
      } finally {
        if (!checkOnly) onRefresh(result);
      }
    },t("结果待核对。请按原号查询，不要重复提交。","Outcome unknown. Check the original operation without resubmitting."));
  }
  const stages: Record<string,string> = {
    DURABLE:t("已记录","Recorded"), PENDING:t("待核对","Pending"), UNKNOWN:t("待核对","Unknown"),
    REJECTED:t("已拒绝","Rejected"), PARTIAL:t("部分完成","Partially completed"), STALE:t("已过期","Expired"),
    READY:t("已就绪","Ready"), BLOCKED:t("受阻","Blocked")
  };
  return <dialog ref={dialog} className="funding-flow" aria-labelledby="funding-flow-title" onCancel={event => {event.preventDefault();close();}}>
    <header>
      <strong>{scope.environment === "paper" ? t("模拟","Paper") : controlled ? t("受控实盘","Controlled live") : t("实盘","Live")}</strong> · {scope.account_id} · {view.asset ?? "—"}
      <h2 tabIndex={-1} ref={heading} id="funding-flow-title">{title[action]}{operation ? t(" · 回执"," · Receipt") : review ? t(" · 查看影响"," · Review") : ""}</h2>
      {book && <small>{book.strategy_id}</small>}
    </header>
    {action === "renew" && !receipt && <p role="alert">{t("确认后将换发资金授权，即使预算和期限不变，原合同也会关闭。重新交易需另签合同。原挂单与成交仍按原分账核对。","Confirmation replaces the grant and closes existing contracts even if budget and expiry are unchanged. Trading requires new contracts. Existing orders and fills stay with their original books.")}</p>}
    {!review && ["add","allocate"].includes(action) && <p>{t("手动可用","Manual free")} {view.manual_free ?? "—"} · {t("授权剩余","Grant left")} {view.grant?.remaining ?? "—"} · {action === "add" ? t("最多可追加","Top-up limit") : t("可分","Allocatable")} {limit ?? "—"}</p>}
    <form hidden={!!review} id="funding-form" onInput={() => setError("")} onSubmit={e => {e.preventDefault();preview(e.currentTarget);}}>
      <fieldset disabled={!!busy || !allowed}><FundingForm {...fields}/></fieldset>
    </form>
    {operation ? <section aria-live="polite">
      <h3>{stages[operation.stage] ?? operation.stage}</h3>
      {operation.stage === "DURABLE" && ["authorize","renew"].includes(action) &&
        <p>{t("权限已记录，未划款。关闭后核对最新余额，另行确认划拨。","Permission recorded. No funds moved. Close this receipt, check current balances and confirm the transfer separately.")}</p>}
      {operation.stage === "STALE" && <p>{t("原预览不再有效，请关闭后刷新账户，重新检查影响。","Close this review, refresh the account and review the impact again.")}</p>}
      {operation.stage === "REJECTED" && <p>{t("请先核对当前权限、余额与未结责任。","Check permissions, balance and outstanding liabilities.")}</p>}
      {!busy && ["UNKNOWN","PENDING","PARTIAL"].includes(operation.stage) && <p>{t("请按原号核对，不要重复提交。","Check the original operation without resubmitting.")}</p>}
      {operation.message && <p>{receiptMessage(operation.message,t)}</p>}
      <p>{t("操作号","Operation")} · {operation.operation_id}</p>
      {operation.steps?.length ? operation.steps.filter(step => step.command_id !== operation.operation_id || step.stage !== operation.stage).map(step => <p key={step.command_id}>{step.command_id} · {stages[step.stage] ?? step.stage}</p>) :
        operation.command_ids.filter(id=>id!==operation.operation_id).map(id => <p key={id}>{id}</p>)}
      {action.startsWith("paper_") && <small>{t("请分别核对进程、发送权限和实际成交。","Verify process, send permission and fills separately.")}</small>}
      {review && <details><summary>{t("原预览","Original review")}</summary><FundingFormReview review={review} zh={zh}/></details>}
    </section> : review && <FundingFormReview review={review} zh={zh}/>}
    {!receipt && !allowed && <p role="alert">{strategyId} {t("当前操作不可用，请刷新账户并核对授权范围。","Unavailable. Refresh the account and check authorization.")}</p>}
    {!receipt && expired && <p role="alert">{t("预览已过期，请返回重新检查。","Review expired. Go back and check again.")}</p>}
    {error && operation === reply && <p role="alert">{error}</p>}
    {busy && <p role="status">{busy === "preview"
      ? t("正在核对预览，尚未提交。","Checking the preview. Nothing submitted yet.")
      : busy === "confirm"
        ? t("正在等待确认回执，请勿重复提交。","Waiting for confirmation. Do not resubmit.")
        : t("正在按原操作号查询回执。","Looking up the original receipt.")}</p>}
    <footer>
      <button onClick={close}>{receipt ? t("关闭","Close") : t("取消","Cancel")}</button>
      {receipt ? <button disabled={!!busy} className="primary" onClick={() => submit(true)}>{t("按原号核对","Check original operation")}</button> :
        review ? <>
          <button disabled={!!busy} onClick={() => {setReview(undefined);setExpired(false);setError("");}}>{t("返回修改","Edit")}</button>
          <button className="primary" disabled={!!busy || expired || !allowed} onClick={() => submit(false)}>{t("确认","Confirm")} · {title[action]}</button>
        </> : <button type="submit" form="funding-form" className="primary" disabled={!!busy || !allowed}>{t("查看影响","Review impact")}</button>}
    </footer>
  </dialog>;
}
