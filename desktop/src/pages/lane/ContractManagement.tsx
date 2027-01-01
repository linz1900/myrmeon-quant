import { useEffect, useMemo, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { contractStages, operatorAccountStop, operatorContract, stopStrategy, submittedContracts,
  type OperatorAccountStop, type OperatorOrder, type OperatorStatus } from "../../api";
import { fundingView } from "../../fundingApi";
import type { Language } from "../../i18n";
import { faultMessage } from "../../personalAccounts";
import { useEconomicRefresh } from "../../refresh";
import { ContractHistory, label as orderLabel, liabilityText, orderProgress, transportText, OrderRefusal } from "./OrderActivity";
import { groupBlocker, inspectRetirements, reviewRetirements, type GroupPhase, type RetirementRow } from "./retirement";
import { afterStop, contractActionReady, matchesSubmission, stopEvidence, type StopEvidence } from "./strategyStop";
import {
  amountTone, buildMonitorItems, classifyContract, displayAmount, fromNanoseconds, isStrategyReceipt,
  closedFundingReceipt, receiptFallbackState, type MonitorStateKind, type StrategyMonitorItem,
} from "./strategyMonitor";
import { contractReference, instanceLabels } from "./contractLabels";
import "./ContractMonitor.css";

type Operation = "WITHDRAW" | "STOP_STRATEGY" | "REDUCE_ONLY" | "CANCEL" | "CLOSE_AND_STOP" | "EMERGENCY_STOP";
type Confirmation = { operation: Operation; order?: OperatorOrder; origin?: string };
export type OperationDraft = { id: string; operation: Operation; revision: string; order?: string; order_revision?: string; origin: string };
type Observation = { account: string; status?: OperatorStatus; verifiedAt?: number; error?: string };
const MONITOR_PAGE_SIZE = 4;

function Time({ ms }: { ms?: number }) {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return <>—</>;
  const date = new Date(ms);
  return <time dateTime={date.toISOString()} title={date.toISOString()}>{date.toLocaleString()}</time>;
}

type ManagementProps = {
  onRecords?: () => void;
  onContract?: (target: import("./accountOrders").OrderContract) => void;
  language: Language; submitted?: string; draft?: OperationDraft; account?: string; accountLabel?: string; scopeKey?: string; onBack?: () => void;
};

export function ContractManagement(props: ManagementProps) {
  // An in-flight reply from a previous registration must never enter this inspector.
  return <ScopedManagement key={JSON.stringify([props.account, props.scopeKey, props.draft])} {...props} />;
}

function ScopedManagement({ language, submitted, draft, account, accountLabel, scopeKey, onBack, onContract, onRecords }: ManagementProps) {
  const zh = language === "zh";
  const t = (cn: string, en: string) => zh ? cn : en;
  const refreshEconomic = useEconomicRefresh();
  const [state, setState] = useState<OperatorStatus>();
  const [selected, select] = useState("");
  const [stop, setStop] = useState<StopEvidence>();
  const [accountStop, setAccountStop] = useState<OperatorAccountStop>();
  const proof = stop?.receipt;

  function setSelected(id: string) {
    if (id !== selected) setStop(undefined);
    setAccountStop(undefined);
    select(id);
  }
  const [pending, setPending] = useState<Confirmation>();
  const [tracked, setTracked] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [group, setGroup] = useState<string[]>([]);
  const [checks, setChecks] = useState<RetirementRow[]>([]);
  const [review, setReview] = useState<{ execute: NonNullable<ReturnType<typeof reviewRetirements>> }>();
  const [notice, setNotice] = useState("");
  const [observations, setObservations] = useState<Record<string, Observation>>({});
  const [statusBusy, setStatusBusy] = useState(false);
  const [statusNonce, setStatusNonce] = useState(0);
  const [statusCheckedAt, setStatusCheckedAt] = useState<number>();
  const [lastGoodFunding, setLastGoodFunding] = useState<{ scope: string; at: number }>();
  const [query, setQuery] = useState("");
  const [page, setPage] = useState(1);
  const running = useRef<AbortController | null>(null);
  const statusSequence = useRef(0);
  const monitorTop = useRef<HTMLElement | null>(null);
  const fundingScope = `${account ?? ""}|${scopeKey ?? account ?? ""}`;

  const submittedQuery = useQuery({
    queryKey: ["contract-monitor", "submitted"],
    queryFn: submittedContracts,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    meta: { economic: true },
  });
  const fundingQuery = useQuery({
    queryKey: ["contract-monitor", "funding", account ?? "", scopeKey ?? account ?? ""],
    queryFn: async () => {
      if (!account) throw Error("ACCOUNT_REQUIRED");
      const view = await fundingView({ environment: "live", account_id: account });
      if (view.environment !== "live" || view.account_id !== account) throw Error("FUNDING_SCOPE_MISMATCH");
      return view;
    },
    enabled: !!account,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    meta: { economic: true },
  });
  const view = fundingQuery.data;
  const fundingVerified = fundingQuery.isSuccess && !fundingQuery.isError && view?.stage === "READY";
  const damagedIds = useMemo(() => new Set((submittedQuery.data ?? [])
    .filter(row => row.receipt === "RECEIPT_UNAVAILABLE").map(row => row.id)), [submittedQuery.data]);
  const allReceipts = useMemo(() => (submittedQuery.data ?? [])
    .filter(row => !damagedIds.has(row.id)), [submittedQuery.data, damagedIds]);
  const draftBlocked = !!draft && (submittedQuery.isPending || damagedIds.has(draft.id));
  const groupBlocked = group.some(id => damagedIds.has(id));
  const items = useMemo<StrategyMonitorItem[]>(() => account
    ? buildMonitorItems(account, allReceipts, view?.books ?? []).sort((a, b) =>
      (b.current?.submitted ?? 0) - (a.current?.submitted ?? 0) || a.strategyId.localeCompare(b.strategyId))
    : [], [account, allReceipts, view?.books]);
  const instances = useMemo(() => instanceLabels(items, item => item.key,
    item => JSON.stringify([item.strategyId, contractReference(item)]), zh), [items, zh]);
  const contractLabel = (reference?: string) => reference
    ? t("合同 ", "Contract ") + reference : t("合同引用未记录", "Contract reference unavailable");
  const primaryIds = useMemo(() => new Set(items.flatMap(item => item.receipts.map(receipt => receipt.id))), [items]);
  const otherReceipts = useMemo(() => allReceipts
    .filter(receipt => !["personal-account", "personal-order"].includes(receipt.strategy) && !primaryIds.has(receipt.id))
    .sort((a, b) => b.submitted - a.submitted), [allReceipts, primaryIds]);
  const matchingItems = useMemo(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (!terms.length) return items;
    return items.filter(item => {
      const haystack = [
        item.strategyId, accountLabel, account, contractReference(item), instances.get(item.key), item.book?.allocation_id ?? "",
        ...item.receipts.flatMap(receipt => [receipt.id, receipt.contract_id ?? "", receipt.market ?? "",
          receipt.instrument ?? "", receipt.outcome ?? "", receipt.venue ?? ""]),
      ].join(" ").toLowerCase();
      return terms.every(term => haystack.includes(term));
    });
  }, [items, query, accountLabel, account, instances]);
  const pageCount = Math.max(1, Math.ceil(matchingItems.length / MONITOR_PAGE_SIZE));
  const safePage = Math.min(Math.max(1, page), pageCount);
  const pageStart = (safePage - 1) * MONITOR_PAGE_SIZE;
  const pageItems = matchingItems.slice(pageStart, pageStart + MONITOR_PAGE_SIZE);
  // While the receipt is open its card shares the inspector's verified read.
  const autoIds = useMemo(() => [...new Set(pageItems
    .filter(item => !!item.book && !!item.current && item.current.id !== proof?.id)
    .map(item => item.current!.id))].sort(), [pageItems, proof?.id]);
  const autoKey = autoIds.join(",");
  const proposalOnly = !!draft;
  const accountName = account ? (accountLabel && accountLabel !== account ? `${accountLabel} (${account})` : account) : "";

  useEffect(() => {
    setObservations({});
    setStatusBusy(false);
    setStatusCheckedAt(undefined);
    setQuery("");
    setPage(1);
    statusSequence.current++;
  }, [fundingScope]);

  useEffect(() => {
    if (page !== safePage) setPage(safePage);
  }, [page, safePage]);

  useEffect(() => {
    if (fundingQuery.isSuccess && view?.stage === "READY" && view.observed_at_ms) {
      setLastGoodFunding({ scope: fundingScope, at: view.observed_at_ms });
    }
  }, [fundingQuery.isSuccess, view?.stage, view?.observed_at_ms, fundingScope]);

  useEffect(() => {
    if (!account || proposalOnly) {
      setStatusBusy(false);
      return;
    }
    const ids = autoKey ? autoKey.split(",") : [];
    const sequence = ++statusSequence.current;
    if (!ids.length) {
      setStatusBusy(false);
      setStatusCheckedAt(Date.now());
      return;
    }
    let alive = true;
    setStatusBusy(true);
    (async () => {
      for (const id of ids) {
        if (!alive || sequence !== statusSequence.current) return;
        try {
          const status = await operatorContract({ id, operation: "STATUS" });
          if (!alive || sequence !== statusSequence.current) return;
          if (status?.account !== account || !matchesSubmission(status, id, allReceipts.find(row => row.id === id))) {
            throw Error("Contract mismatch");
          }
          const verifiedAt = fromNanoseconds(status.observed_at_ns) ?? Date.now();
          setObservations(previous => ({
            ...previous,
            [id]: { account, status, verifiedAt },
          }));
        } catch (reason) {
          if (!alive || sequence !== statusSequence.current) return;
          setObservations(previous => ({
            ...previous,
            [id]: { ...previous[id], account, error: faultMessage(reason) },
          }));
        }
      }
      if (alive && sequence === statusSequence.current) {
        setStatusBusy(false);
        setStatusCheckedAt(Date.now());
      }
    })();
    return () => { alive = false; };
  }, [account, proposalOnly, autoKey, statusNonce, scopeKey]);

  useEffect(() => () => {
    running.current?.abort();
    statusSequence.current++;
  }, []);

  useEffect(() => {
    if (damagedIds.has(selected)) {
      setSelected("");
      setState(undefined);
      setPending(undefined);
      setError("");
    }
    if (groupBlocked) {
      setGroup(previous => previous.filter(id => !damagedIds.has(id)));
      clearGroupView();
    }
  }, [damagedIds, selected, groupBlocked]);

  useEffect(() => {
    if (!draft || draftBlocked) return;
    let current = true;
    setBusy(true);
    setSelected(draft.id);
    setError("");
    const request: Record<string, string> = { id: draft.id, operation: "STATUS" };
    if (draft.operation === "CANCEL" && draft.order) request.order = draft.order;
    operatorContract(request).then(row => {
      if (!current) return;
      const order = row?.orders?.find(o => o.id === draft.order);
      if (!matchesSubmission(row, draft.id, allReceipts.find(receipt => receipt.id === draft.id), request.order)
        || (account && row.account !== account) ||
        row.revision !== draft.revision || row.stopped ||
        (draft.operation === "CANCEL" && (!order || !orderProgress(order, zh).canCancel || order.revision !== draft.order_revision)) ||
        ((draft.operation === "REDUCE_ONLY" || draft.operation === "CLOSE_AND_STOP") &&
          !contractActionReady(row, draft.operation)) ||
        (!row.restored && draft.operation !== "EMERGENCY_STOP")) {
        setError(t("提案已失效或操作不可用，请重新核对合同。", "Stale or unavailable proposal. Check the contract again."));
        return;
      }
      setState(row);
      setPending({ operation: draft.operation, origin: draft.origin, order: draft.operation === "CANCEL" ? order : undefined });
    }).catch(() => {
      if (current) setError(t("无法核对提案，未执行。", "Cannot verify the proposal. No action taken."));
    }).finally(() => { if (current) setBusy(false); });
    return () => { current = false; };
  }, [draft?.id, draft?.revision, draft?.operation, draft?.order, draft?.order_revision, draft?.origin, draftBlocked]);

  const phases: Record<GroupPhase, string> = {
    CHECK: t("复核授权和合同版本", "Recheck grants and revisions"),
    REDUCE: t("限制新增仓位", "Restrict new exposure"),
    DURABLE: t("核对限制已持久化", "Check durable restrictions"),
    EXIT: t("请求合同退场", "Request approved exit"),
  };

  function clearGroupView() {
    setChecks([]);
    setNotice("");
    setReview(undefined);
  }

  async function inspectGroup(preview: boolean) {
    if (busy || groupBlocked || group.length < 2) return;
    setBusy(true);
    setPending(undefined);
    setError("");
    clearGroupView();
    setState(undefined);
    setSelected("");
    setTracked("");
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
    if (!review || busy || groupBlocked || running.current) return;
    const controller = new AbortController();
    running.current = controller;
    setBusy(true);
    setReview(undefined);
    setError("");
    setChecks([]);
    try {
      const result = await review.execute(operatorContract, (phase, id) =>
        setNotice(phases[phase] + " · " + id.slice(0, 10)), controller.signal);
      setNotice(t("已收到退场请求回执 ", "Exit requests acknowledged ") + result.requested.length +
        t(" 份。成交和停止状态请以最新核对为准。", ". Refresh to verify fills and stops."));
      if (result.failed) setError(phases[result.failed.phase] + " · " + result.failed.id +
        t(" 未确认，已中断后续请求。原有限制仍保留。请先核对各合同，勿盲目重发。",
          " unconfirmed. Further requests stopped. Existing restrictions remain. Reconcile each contract before proceeding."));
      if (!controller.signal.aborted) setChecks(await inspectRetirements(group, operatorContract));
    } finally {
      void refreshEconomic();
      setStatusNonce(value => value + 1);
      running.current = null;
      setBusy(false);
    }
  }

  const labels: Record<Operation, string> = {
    WITHDRAW: t("撤回请求", "Withdraw request"),
    STOP_STRATEGY: t("停止此策略", "Stop this strategy"),
    REDUCE_ONLY: t("停止开仓", "Stop opening"),
    CLOSE_AND_STOP: t("平仓并停止", "Exit and stop"),
    EMERGENCY_STOP: t("紧急停止整个账户发送", "Emergency account stop"),
    CANCEL: t("撤销此单", "Cancel this order"),
  };
  const explanations: Record<Operation, string> = {
    WITHDRAW: t("仅在发送前撤回。以服务核对结果为准。", "Withdraw only before dispatch. Check the resulting service status."),
    STOP_STRATEGY: t("停止此策略发单。合同结束后闲钱自动共享。持仓保留，挂单仍可能成交，预占释放后自动共享。", "Stop this strategy. When the contract ends, idle cash rejoins the pool. Positions remain. Orders may still fill and keep their reserves until released."),
    REDUCE_ONLY: t("继续执行原有退场规则。已发挂单可能成交。此合同无法在这里恢复开仓。", "Existing exit rules continue. Working orders can still fill. This contract cannot reopen here."),
    CLOSE_AND_STOP: t("按已批准的减仓规则退场，永续空头可能买入平仓。挂单仍可能成交，请逐笔处理。超时或次数用尽可能留仓。", "Use approved reduction rules. Shorts close with buys. Check working orders individually. Exposure can remain at the time or attempt limit."),
    EMERGENCY_STOP: t("立即停止发送，包括新的保护单和撤单。已有挂单、持仓及对账保留。", "Halt sends including new protective orders and cancellations. Working orders, positions and reconciliation remain."),
    CANCEL: t("只撤销选中订单的未成交部分。撤单期间仍可能成交。", "Request cancellation of the selected remainder only. Fills can still arrive."),
  };

  async function refresh(id: string, change?: Confirmation, resumeOwner = false) {
    if (busy) return;
    if (!id) { await refreshAll(); return; }
    if (damagedIds.has(id)) return;
    setBusy(true);
    setPending(undefined);
    setError("");
    setSelected(id);
    clearGroupView();
    const order = change?.order?.id ?? (selected === id ? tracked : "");
    setTracked(order);
    const stopping = change?.operation === "STOP_STRATEGY";
    const operation = resumeOwner ? "RESUME_OWNER" : stopping ? "STATUS" : change?.operation ?? "STATUS";
    const request: Record<string, string> = { id, operation };
    if (change && !stopping && (operation !== "EMERGENCY_STOP" || change.origin)) request.revision = state!.revision;
    if (order && (operation === "STATUS" || operation === "CANCEL")) request.order = order;
    if (change?.order) request.order_revision = change.order.revision;
    setState(undefined);
    try {
      const original = allReceipts.find(row => row.id === id);
      let evidence = proof?.id === id ? stop : undefined;
      if (stopping) {
        if (!state || !matchesSubmission(state, id, original)) throw Error("Contract mismatch");
        const reply = await stopStrategy(id, state.revision);
        evidence = stopEvidence(state, reply);
        if (!evidence) throw Error(t("停止回执未核实。", "Stop receipt unverified."));
        setStop(evidence);
        setObservations(previous => {
          const remaining = { ...previous };
          delete remaining[id];
          return remaining;
        });
      }
      const next = operation === "EMERGENCY_STOP"
        ? await operatorAccountStop(id, request.revision) : await operatorContract(request);
      if ("schema" in next) {
        if (operation !== "EMERGENCY_STOP" || next.schema !== "myrmeon-operator-account-stop/1"
            || next.id !== id || !state || next.account !== state.account || next.stopped !== true
            || next.send_control !== "PARENT_STOP" || typeof next.stop_durable !== "boolean") {
          throw Error(t("账户停止结果未核实。", "Account stop unverified."));
        }
        setStop(undefined);
        setAccountStop(next);
        setObservations({});
        return;
      }
      if (!matchesSubmission(next, id, original, request.order)) throw Error(t("合同不匹配。", "Contract mismatch."));
      if (evidence) {
        const updated = afterStop(evidence, next);
        if (!updated) throw Error(t("快照过期或范围不匹配。", "Stale or mismatched snapshot."));
        setStop(updated);
      }
      setState(next);
    } catch (reason) {
      setError(t("当前状态未知。请刷新原合同核对，勿重复提交。", "Status unknown. Refresh the original contract before taking further action.") + " " + String(reason));
    } finally {
      if (change || resumeOwner) {
        void refreshEconomic();
        setStatusNonce(value => value + 1);
      }
      setBusy(false);
    }
  }

  async function refreshAll() {
    setError("");
    await Promise.allSettled([
      proof ? refresh(proof.id) : Promise.resolve(),
      submittedQuery.refetch(),
      account ? fundingQuery.refetch() : Promise.resolve(),
    ]);
    setStatusNonce(value => value + 1);
  }

  async function checkStages(id: string) {
    if (busy) return;
    setBusy(true);
    setPending(undefined);
    clearGroupView();
    setError("");
    setState(undefined);
    setSelected("");
    try {
      const row = await contractStages(id);
      if (row.id !== id) throw Error("Receipt mismatch");
      const stage = row.stages.activate;
      const result = stage?.status !== "DURABLE"
        ? t("还未核实持久回执，请按原编号核对，勿重复提交。", "Receipt unverified. Check the original reference before taking any further action.")
        : row.worker?.worker_ready && !row.worker.error
        ? t("合同已记录，策略进程就绪。请另行核对发送权限和订单。", "Contract recorded. The strategy process is ready. Check send permission and orders separately.")
        : t("合同已记录，当前未核实策略进程就绪。", "Contract recorded. No ready strategy process confirmed.");
      setNotice(id.slice(0, 10) + " · " + result);
    } catch (reason) {
      setError(t("原回执未核实，请勿重复提交。", "Original receipt unverified. Do not resubmit.") + " " + String(reason));
    } finally {
      setBusy(false);
    }
  }

  function stateDetail(code: string) {
    const closed = closedFundingReceipt(code, t);
    if (closed) return closed;
    switch (code) {
      case "authorized": return t("发送已授权，策略可按合同运行。", "Sending is authorized under this contract.");
      case "reducing": return t("运行中 · 已停止开仓，仅按规则减仓。", "Running · reduce only under its rules.");
      case "stopped": return t("发送已停止，停止已持久记录。", "Sending is stopped and the stop is durable.");
      case "stop_unconfirmed": return t("快照显示已停发，未确认停止已持久记录。", "The snapshot shows sending stopped. It does not confirm persistence.");
      case "restoring": return t("等待恢复合同状态。", "Waiting for contract state to be restored.");
      case "draining": return t("正在按已批准的规则退场。", "Winding down under its approved exit rules.");
      case "waiting_send": return t("等待发送条件。", "Waiting for its send condition.");
      case "send_inactive": return t("尚未发送：没有有效的发送租约或授权。", "Not sending: no active send lease or send authorization.");
      case "no_observation": return t("尚未取得当前状态。", "No current status observation yet.");
      case "unavailable": return t("状态读取失败，显示上一次核实时间。", "Status unavailable. Showing the last verified time.");
      case "submission_pending": return t("提交或资金处理仍在等待回执。", "Submission or funding is still awaiting a receipt.");
      case "not_accepted": return t("提交未完成，当前没有有效运行合同。", "Submission did not complete; no active contract.");
      case "no_current_book": return t("当前账户资金视图没有匹配的分账。", "No matching book in this account’s funding view.");
      case "no_receipt": return t("找到分账，但未匹配到合同回执。", "A book exists, but no contract receipt matched it.");
      default: return t("状态尚待核对。", "Status needs verification.");
    }
  }
  const stateLabels: Record<MonitorStateKind | "checking", string> = {
    running: t("运行中", "Running"),
    stopped: t("已停止", "Stopped"),
    pending: t("等待中", "Pending"),
    unknown: t("未知", "Unknown"),
    checking: t("核对中…", "Checking…"),
  };
  const groupsCount = allReceipts.filter(receipt => !receipt.desk_activation && isStrategyReceipt(receipt)
    && (!account || receipt.account === account)).length;

  const cards = pageItems.map(item => {
    const itemObservations = item.current && item.current.id === proof?.id
      ? { account: proof.account, status: state, verifiedAt: fromNanoseconds(state?.observed_at_ns), error }
      : item.current ? observations[item.current.id] : undefined;
    const observed = itemObservations?.account === account ? itemObservations : undefined;
    let info = receiptFallbackState(item.current, !!item.book);
    let checking = false;
    if (item.book && item.current) {
      if (observed?.error) info = { kind: "unknown", code: "unavailable" };
      else if (observed?.status) info = classifyContract(observed.status);
      else if (statusBusy) checking = true;
      else info = { kind: "unknown", code: "no_observation" };
    } else if (item.book && !item.current) {
      info = { kind: "unknown", code: "no_receipt" };
    }
    const shownKind: MonitorStateKind | "checking" = checking ? "checking" : info.kind;
    const previousKind = observed?.status ? classifyContract(observed.status).kind : undefined;
    return { item, info, shownKind, checking, observed, previousKind };
  });

  const lastFundingAt = lastGoodFunding?.scope === fundingScope ? lastGoodFunding.at : undefined;
  const lastUpdated = Math.max(submittedQuery.dataUpdatedAt || 0, fundingQuery.dataUpdatedAt || 0, statusCheckedAt || 0) || undefined;
  const refreshing = submittedQuery.isFetching || fundingQuery.isFetching || statusBusy;
  const pageEnd = Math.min(pageStart + MONITOR_PAGE_SIZE, matchingItems.length);
  const rangeLabel = matchingItems.length
    ? t(`显示第 ${pageStart + 1}–${pageEnd} 项，共 ${matchingItems.length} 项`, `Showing ${pageStart + 1}–${pageEnd} of ${matchingItems.length}`)
    : t("没有匹配的合同。", "No matching contracts.");
  const selectedReceipt = allReceipts.find(receipt => receipt.id === selected);
  const showInspector = !!selected && !damagedIds.has(selected) && (!!state || !!proof || !!accountStop || busy || !!error);
  const allOtherReceipts = otherReceipts;
  function goToPage(next: number) {
    const bounded = Math.min(Math.max(1, next), pageCount);
    if (bounded === safePage) return;
    setPage(bounded);
    monitorTop.current?.scrollIntoView({ block: "start" });
  }

  return <section ref={monitorTop} className={`contract-monitor${proposalOnly ? " proposal-only" : ""}`} aria-label={proposalOnly ? t("Agent 操作提案", "Agent action proposal") : t("我的合同", "My contracts")}>
    {proposalOnly ? <header className="monitor-head monitor-proposal-head">
      {onBack && <button className="ghost" disabled={busy} onClick={onBack}>{t("← 返回提案列表", "← Back to proposals")}</button>}
      <div><h2>{t("Agent 操作提案", "Agent action proposal")}</h2>
        <p className="muted">{t("提案只是一份待核对的草稿，不会自行执行。先复核原合同，再决定是否确认。", "This is a draft for review, not an instruction to execute. Verify the original contract before confirming.")}</p></div>
    </header> : <>
      <header className="monitor-head">
        <div><h2>{t("我的合同", "My contracts")}</h2>
          <p className="muted">{account ? t(`${accountName} 的已提交合同。草稿请到「导入策略」查看。`,
            `Submitted contracts for ${accountName}. Find drafts in Import Strategy.`)
            : t("请先在上方选择账户，再查看该账户的合同。", "Choose an account above to see its contracts.")}</p></div>
        <div className="monitor-toolbar">
          {onRecords && <button type="button" className="ghost" disabled={busy} onClick={onRecords}>{t("实盘记录", "Live trading records")}</button>}
          {lastUpdated && <span className="monitor-updated">{t("更新于", "Updated")} <Time ms={lastUpdated} /></span>}
          <button className="ghost" disabled={refreshing} onClick={() => void refreshAll()}>{refreshing ? t("正在刷新…", "Refreshing…") : t("刷新", "Refresh")}</button>
          {submitted && !submittedQuery.isPending && !damagedIds.has(submitted) && <button className="ghost" disabled={busy || refreshing} onClick={() => void refresh(submitted)}>{t("查看刚提交的合同", "Inspect latest submission")}</button>}
        </div>
      </header>
      {submittedQuery.isError && <p role="alert" className="monitor-banner">{t("合同回执不可用：", "Contract receipts unavailable: ")}{faultMessage(submittedQuery.error)}</p>}
      {fundingQuery.isError && <p role="alert" className="monitor-banner">{t("资金与盈亏数据不可用：", "Funding and P&L unavailable: ")}{typeof fundingQuery.error === "string" || fundingQuery.error instanceof Error
        ? faultMessage(fundingQuery.error) : t("请刷新后重试。", "Refresh to try again.")}{lastFundingAt ? t(" 上一次核实时间：", " Last verified: ") : ""}{lastFundingAt && <Time ms={lastFundingAt} />}</p>}
      {!fundingQuery.isError && view && view.stage !== "READY" && <p role="status" className="monitor-banner">{t("账户资金快照尚未核实，盈亏暂不可用。", "The account funding snapshot is not verified. P&L is unavailable.")}</p>}
      {account && fundingQuery.isPending && <p role="status" className="muted">{t("正在核对账户资金与分账…", "Checking account funding and books…")}</p>}
      {submittedQuery.isPending && <p role="status" className="muted">{t("正在读取合同回执…", "Reading contract receipts…")}</p>}
      {notice && <p role="status" className="monitor-notice">{notice}</p>}
      {!account && submittedQuery.isSuccess && <p className="muted small">{t("已读取历史回执；选择账户后可查看关联策略、运行状态与盈亏。", "Historical receipts are available below. Select an account to see its strategies, state and P&L.")}</p>}
      {account && items.length > 0 && <div className="monitor-filters">
        <div className="monitor-search">
          <input type="search" aria-label={t("搜索策略", "Search strategies")}
            placeholder={t("搜索账户、合同、策略、市场或编号", "Search account, contract, strategy, market or ID")}
            value={query} onChange={event => { setQuery(event.target.value); setPage(1); }} />
          {query && <button className="ghost" onClick={() => { setQuery(""); setPage(1); }}>{t("清除", "Clear")}</button>}
        </div>
        <span className="monitor-range" role="status">{rangeLabel}</span>
      </div>}
      {account && submittedQuery.isSuccess && items.length === 0 && !submittedQuery.isError && <div className="panel monitor-empty">
        <strong>{t("这个账户还没有策略合同。", "No strategy contracts for this account yet.")}</strong>
        <p className="muted">{t("这里显示策略合同的运行状态和盈亏。单次订单请查看「我的订单」。", "Strategy status and book P&L appear here. Find individual orders in My orders.")}</p>
      </div>}
      {account && items.length > 0 && matchingItems.length === 0 && <div className="panel monitor-empty">
        <strong>{t("没有匹配的策略合同。", "No strategy contracts match this search.")}</strong>
        <p className="muted">{t("试试其他策略名、市场、结果或合同编号。", "Try another strategy name, market, outcome or contract ID.")}</p>
        <button className="ghost" onClick={() => { setQuery(""); setPage(1); }}>{t("清除搜索", "Clear search")}</button>
      </div>}
      <div className="monitor-grid">{cards.map(({ item, info, shownKind, observed, previousKind }) => {
        const receipt = item.current;
        // Contract generation comes from the submitted binding, never from list order or a grant.
        const binding = receipt?.order_binding;
        const version = binding && binding.contract_id && binding.contract_id === contractReference(item)
          && Number.isSafeInteger(binding.generation) && binding.generation > 0
          ? binding.generation : "—";
        const isLatest = !!submitted && item.receipts.some(row => row.id === submitted);
        const book = item.book;
        const pnlReady = fundingVerified && !!book;
        const profitText = pnlReady ? displayAmount(book.profit) : null;
        const pnlAvailable = pnlReady && profitText !== null;
        const profitTone = amountTone(book?.profit);
        const unrealized = pnlReady ? displayAmount(book.unrealized_profit) : null;
        const contractRefs = new Set(item.receipts.map(row => row.contract_id ?? row.id)).size;
        const asset = view?.asset ?? "";
        const venue = receipt?.venue === "polymarket" ? "Polymarket" : receipt?.venue === "binance" ? "Binance" : receipt?.venue;
        const marketTitle = receipt?.market || receipt?.instrument;
        const marketParts = [venue, marketTitle, receipt?.outcome].filter((part): part is string => !!part);
        const latestSubmitted = receipt?.submitted ?? item.receipts[0]?.submitted;
        const statusTime = observed?.verifiedAt;
        const missingPnlNote = !book
          ? t("没有匹配到本账户的分账。", "No matching book for this account.")
          : !pnlReady
            ? <>{t("盈亏不可用", "P&L unavailable")}{lastFundingAt && <> · {t("上次核实", "last verified")} <Time ms={lastFundingAt} /></>}</>
            : profitText === null
              ? t("净收益不可核实，请检查费用折算、结算与对账。", "Net profit is unavailable. Check fee valuation, settlement and reconciliation.")
              : null;
        return <article key={item.key} className={`panel monitor-card${isLatest ? " monitor-card-focus" : ""}`}>
          <div className="monitor-card-head">
            <div className="monitor-identity">
              <div className="monitor-title">
                <h3>{item.strategyId}</h3>
                <span className="monitor-version">{t("合同版本", "Contract version")} {version}</span>
                {instances.has(item.key) && <span className="badge">{instances.get(item.key)}</span>}
                <span className={`monitor-state ${shownKind}`}><span className="dot" aria-hidden="true" />{stateLabels[shownKind]}</span>
                {isLatest && <span className="badge badge-warn">{t("最新提交", "Latest submission")}</span>}
              </div>
              <p className="monitor-market">{marketParts.length ? marketParts.join(" · ") : t("市场信息暂缺", "Market information unavailable")}</p>
              <p className="monitor-context">{accountLabel || account} · {contractLabel(contractReference(item))}</p>
              <p className="monitor-state-detail">{stateDetail(info.code)}</p>
            </div>
            <div className="monitor-pnl" title={t("分账级盈亏涵盖使用此分账的全部合同，不是单份合同盈亏。", "Book-level P&L covers every contract using this book, not one contract.")}>
              <span className="monitor-pnl-label">{t("分账已实现净盈亏", "Book net realized P&L")}</span>
              {pnlAvailable
                ? <strong className={`monitor-pnl-value ${profitTone}`}>{profitText} {asset && <small>{asset}</small>}</strong>
                : <strong className="monitor-pnl-value unavailable">—</strong>}
              {missingPnlNote && <span className="monitor-pnl-note">{missingPnlNote}</span>}
              {unrealized !== null && <span className="monitor-pnl-sub">{t("未实现", "Unrealized")} {unrealized} {asset} · {t("未扣退出费", "before exit fees")}</span>}
              {pnlReady && contractRefs > 1 && <span className="monitor-reuse">{t(`共享分账 · 关联 ${contractRefs} 份合同`, `Shared book · ${contractRefs} contracts`)}</span>}
            </div>
          </div>
          {!observed?.error && (observed?.status?.unknown_count ?? 0) > 0 &&
            <p className="monitor-error-note">{t("订单结果待核对。策略结束不代表订单已撤销。请到交易所核对挂单和成交，避免重复提交。", "Order status unconfirmed. A strategy can end while an order remains open. Check open orders and fills on the exchange before resubmitting.")}</p>}
          {observed?.error && previousKind && <p className="monitor-last-verified">{t("上一次核实：", "Last verified: ")}{stateLabels[previousKind]} · <Time ms={observed.verifiedAt} /></p>}
          {observed?.error && <p className="monitor-error-note">{observed.error}</p>}
          <div className="monitor-card-footer">
            <div className="monitor-times">
              <span>{t("提交", "Submitted")} <Time ms={(latestSubmitted ?? 0) * 1000} /></span>
              <span>{t("状态核对", "State checked")} <Time ms={statusTime} /></span>
              {book && <span>{t("分账", "Book")} <Time ms={pnlReady ? view?.observed_at_ms : lastFundingAt} /></span>}
            </div>
            {receipt && <button className="ghost monitor-manage" disabled={busy} onClick={() => void refresh(receipt.id)}>
              {book ? t("管理", "Manage") : t("核对合同", "Inspect contract")}
            </button>}
          </div>
          <details className="monitor-card-details" open={query.trim() && !book ? true : undefined}>
            <summary>{t("详情与原始回执", "Details and original receipts")}</summary>
            <dl className="monitor-facts">
              <div><dt>{t("账户", "Account")}</dt><dd>{account}</dd></div>
              <div><dt>{t("回执编号", "Receipt ID")}</dt><dd><code>{receipt?.id ?? "—"}</code></dd></div>
              <div><dt>{t("合同引用", "Contract reference")}</dt><dd><code>{contractReference(item) ?? "—"}</code></dd></div>
              <div><dt>{t("分账", "Book")}</dt><dd><code>{book?.allocation_id ?? "—"}</code></dd></div>
              <div><dt>{t("授权截止", "Authorized until")}</dt><dd>{receipt?.expires_at ?? "—"}</dd></div>
              {!book?.account_task_v1 && <div><dt>{t("初始本金", "Initial principal")}</dt><dd>{book ? (displayAmount(book.initial_principal) ?? "—") : "—"} {book && asset}</dd></div>}
              {book?.account_task_v1 ? <div><dt>{t("资金来源", "Funding source")}</dt><dd>{t("账户余额，按订单预占", "Account balance reserved per order")}</dd></div>
                : <div><dt>{t("分账可用", "Book free")}</dt><dd>{book ? (pnlReady ? (displayAmount(book.free) ?? "—") : "—") : "—"} {book && asset}</dd></div>}
              <div><dt>{t("报价币盈亏口径", "P&L basis")}</dt><dd>{t("仅分账级，不按单份合同拆分。", "Book-level only; not split per contract.")}</dd></div>
            </dl>
            {book && <p className="monitor-book-note">{t("盈亏来自账户资金快照，覆盖使用此分账的全部合同。缺失或过期时不会当作零，也不会计入任何合计。",
              "P&L comes from the account funding snapshot and covers every contract using this book. Missing or stale values are shown as unavailable and are never totalled here.")}</p>}
            {item.receipts.length > 0 && <div className="monitor-receipts">
              <strong>{t("原始回执", "Original receipts")}</strong>
              {item.receipts.map(row => <div key={row.id} className="monitor-receipt-row">
                <span style={{ overflowWrap: "anywhere" }}>{row.strategy} · {contractLabel(row.contract_id)}</span>
                <time>{new Date(row.submitted * 1000).toLocaleString()}</time>
                <code title={row.id}>{row.id.slice(0, 12)}</code>
                <span>{closedFundingReceipt(row.receipt, t) || row.receipt}</span>
                {row.id === receipt?.id && <span className="badge badge-warn">{t("当前", "current")}</span>}
                <button className="ghost" disabled={busy} onClick={() => void refresh(row.id)}>{t("核对原回执", "Inspect receipt")}</button>
              </div>)}
            </div>}
            {receipt?.desk_activation && <button className="ghost" disabled={busy} onClick={() => void checkStages(receipt.id)}>
              {t("核对激活回执", "Check activation receipt")}
            </button>}
            {receipt && groupsCount > 1 && !receipt.desk_activation && <label className="monitor-check">
              <input type="checkbox" checked={group.includes(receipt.id)}
                aria-label={t("核对合同 ", "Check contract ") + item.strategyId + " " + receipt.id}
                disabled={busy || (!group.includes(receipt.id) && group.length >= 16)}
                onChange={event => {
                  setPending(undefined);
                  clearGroupView();
                  setError("");
                  setGroup(event.target.checked ? [...group, receipt.id] : group.filter(id => id !== receipt.id));
                }} />
              {t("加入批量退出核对", "Select for bulk exit review")}
            </label>}
          </details>
        </article>;
      })}</div>
      {pageCount > 1 && <nav className="monitor-pagination" aria-label={t("合同分页", "Contract pages")}>
        <button className="ghost" disabled={safePage <= 1} onClick={() => goToPage(safePage - 1)}>{t("上一页", "Previous")}</button>
        <span aria-live="polite">{t(`第 ${safePage} / ${pageCount} 页`, `Page ${safePage} of ${pageCount}`)}</span>
        <button className="ghost" disabled={safePage >= pageCount} onClick={() => goToPage(safePage + 1)}>{t("下一页", "Next")}</button>
      </nav>}
      {groupsCount > 1 && <details className="panel monitor-bulk">
        <summary>{t("批量退出核对", "Bulk exit review")} · {group.length}/{groupsCount}</summary>
        <p className="muted small">{t("在合同详情中勾选 2–16 份。预览只读取状态，不会提交请求。", "Select 2–16 contracts in their details. Preview only reads state.")}</p>
        <div className="toolbar">
          <button className="ghost" disabled={busy || group.length < 2} onClick={() => void inspectGroup(false)}>
            {t("核对所选退场状态", "Check selected exits")} ({group.length})
          </button>
          <button className="ghost" disabled={busy || group.length < 2} onClick={() => void inspectGroup(true)}>
            {t("预览联合平仓并停止", "Review group exit and stop")}
          </button>
        </div>
      </details>}
      {checks.length > 0 && <section className="panel monitor-checks">
        <p role="status">{t("各自快照中退场已核清", "Exits verified at their respective snapshots")} {checks.filter(row => row.verified).length} / {checks.length}</p>
        <div className="table-wrap"><table>
          <thead><tr><th>{t("合同", "Contract")}</th><th>{t("快照", "Snapshot")}</th><th>{t("持仓数", "Positions")}</th>
            <th>{t("订单 / 责任", "Orders / liabilities")}</th><th>{t("退场", "Exit")}</th></tr></thead>
          <tbody>{checks.map(({ id, row, verified }) => <tr key={id}>
            <td><button className="link" disabled={busy} onClick={() => void refresh(id)}>{row?.strategy} · {id.slice(0, 10)}</button>
              {row && <div>{row.account} · {row.venue} · {row.instrument} · {row.outcome}</div>}
              {review && row && <small>{row.contract} · {row.expires_at}</small>}</td>
            <td>{row ? <Time ms={fromNanoseconds(row.observed_at_ns)} /> : "—"}</td>
            <td>{row?.position_count ?? "—"}{row?.positions?.map((position, index) =>
              <div key={index}>{position.instrument ?? position.asset} {position.side} {position.quantity}</div>)}</td>
            <td>{row ? (row.orders_state ?? t("未知", "Unknown")) + " / " + (row.economic_state ?? t("未知", "Unknown")) : t("未知", "Unknown")}</td>
            <td>{verified ? t("已核清", "Verified") : !row ? t("状态未知", "Status unknown") :
              row.stopped ? t("已停发，未核清", "Stopped, unverified") :
              row.draining ? row.exit_phase : row.reducing ? t("只减仓", "Reducing only") : t("运行中", "Running")}
              {row?.reducing && !row.reduction_durable && <div>{t("限制待持久化", "Awaiting persistence")}</div>}
              {review && row && <div>{row.draining ? t("跳过，已在退场", "Skip existing exit") :
                row.handoff_protection ? t("撤保护单后退场", "Hand off protection") : labels.CLOSE_AND_STOP}</div>}</td>
          </tr>)}</tbody>
        </table></div>
        {review && !groupBlocked && <div role="group">
          <strong>{t("联合平仓并停止", "Group exit and stop")} · {checks.filter(row => !row.row?.draining).length}</strong>
          <p>{t("先逐份停止开仓并核对日志，再按各自已批准的规则请求退场。各服务独立执行，可能部分成功。已生效的限制无法在这里撤回。请保持页面打开。",
            "Block opening on each contract, verify persistence, then request approved exits separately. Partial completion is possible. Restrictions cannot be reversed here. Keep this page open.")}</p>
          <p>{explanations.CLOSE_AND_STOP}</p>
          {checks.some(row => !row.row?.draining && row.row?.handoff_protection) && <p role="alert">
            {t("标记为撤保护单的合同会请求撤销可识别的保护单和减仓单。中断可能使余仓失去保护。",
              "Marked contracts request cancellation of protection and reduction orders. Interruption can leave residual positions unprotected.")}
          </p>}
          <button disabled={busy} onClick={() => void confirmGroup()}>{t("确认联合平仓并停止", "Confirm group exit and stop")}</button>{" "}
          <button disabled={busy} onClick={() => setReview(undefined)}>{t("返回", "Back")}</button>
        </div>}
      </section>}
      {busy && running.current && <button className="ghost" onClick={() => running.current?.abort()}>
        {t("中断后续请求（已提交的继续执行）", "Interrupt remaining requests (submitted actions continue)")}
      </button>}
      {allOtherReceipts.length > 0 && <details className="monitor-history">
        <summary>{t("其他回执与手动订单", "Other receipts and manual orders")} · {allOtherReceipts.length}</summary>
        <p className="muted small">{t("这里保留旧回执、其他账户的回执及手动订单记录。手动订单请在「我的订单」查看。本页不会自动查询这些历史状态。",
          "Earlier receipts, other accounts and manual orders stay available here. Check manual orders in My orders. This page does not automatically poll these historical states.")}</p>
        {allOtherReceipts.map(row => <div key={row.id} className="monitor-history-row">
          <strong style={{ overflowWrap: "anywhere" }}>{row.strategy} · {contractLabel(row.contract_id)}</strong>
          <code title={row.id}>{row.id.slice(0, 12)}</code>
          <span>{row.account ?? t("账户未记录", "Account not recorded")}</span>
          <time>{new Date(row.submitted * 1000).toLocaleString()}</time>
          <span>{closedFundingReceipt(row.receipt, t) || row.receipt}</span>
          <button className="ghost" disabled={busy} onClick={() => void refresh(row.id)}>{t("查看原回执", "Open original receipt")}</button>
        </div>)}
      </details>}
      {error && !showInspector && <p role="alert">{error}</p>}
    </>}
    {[...damagedIds].filter(id => !proposalOnly || draft?.id === id).map(id =>
      <div className="monitor-banner" role="alert" key={id}>
        {t("本地回执无法核实，仅供查阅。请勿重复提交。", "Local receipt unavailable. Read only. Do not resubmit.")}{" "}
        <code style={{ overflowWrap: "anywhere" }}>{id}</code>
      </div>)}
    {showInspector && <section className="panel contract-inspector" aria-label={t("合同操作面板", "Contract controls")}>
      <div className="monitor-inspector-head">
        <div><h3>{accountStop ? accountStop.account : state ? `${state.account} · ${state.strategy}` : selectedReceipt?.strategy ?? t("合同状态", "Contract status")}</h3>
          {!accountStop && !proposalOnly && selectedReceipt && <p className="muted small" style={{ overflowWrap: "anywhere" }}>
            {selectedReceipt.account && selectedReceipt.account === account && accountLabel && <>{accountLabel} · </>}
            {contractLabel(selectedReceipt.contract_id)}
          </p>}
          {state && <p className="muted small">{state.venue} · {state.instrument}{state.outcome ? " · " + state.outcome : ""}</p>}</div>
        <button className="ghost" disabled={busy} onClick={() => { setSelected(""); setState(undefined); setPending(undefined); setError(""); }}>{t("关闭", "Close")}</button>
      </div>
      {accountStop && <section role={accountStop.stop_durable ? "status" : "alert"} className="monitor-notice">
        <strong>{t("账户已紧急停止发送", "Emergency stop confirmed for this account")}</strong>
        <p>{accountStop.stop_durable
          ? t("停止已持久记录。", "The stop was recorded durably.")
          : t("本次运行已停止发送，持久化未确认。重启前请核对账户。", "Sending stopped for this session. Persistence is unconfirmed. Check the account before restart.")}</p>
        <p>{t("原合同代次无法核实，已隐藏合同详情。挂单仍可能成交，请在账户中核对。",
          "The original contract generation could not be verified. Contract details are hidden. Working orders may still fill. Check the account.")}</p>
      </section>}
      {proof && <section role="status" className="monitor-notice" style={{ overflowWrap: "anywhere" }}>
        <strong>{t("策略停止已持久记录", "Durable strategy stop receipt")}</strong>
        {" · "}{proof.replayed ? t("重放回执接收时间", "Replay received") : t("回执接收时间", "Received")}
        {" "}<Time ms={fromNanoseconds(proof.received_at_ns)} />
        <div>{proof.account} · {proof.strategy} · {proof.target === "CAPITAL_CONTRACT"
          ? t(`资金合同 ${proof.contract} · 第 ${proof.generation} 代`, `Capital contract ${proof.contract} · Generation ${proof.generation}`)
          : t("仅策略标签", "Strategy tag only")}</div>
        <div>{t("命令", "Command")} <code>{proof.command_id}</code></div>
        <div>{t("复核版本", "Reviewed revision")} <code>{proof.revision}</code></div>
        <p>{t("回执仅证明当时的停止已记录。挂单仍可能成交，持仓和结算需要另行核对。",
          "This receipt confirms the stop recorded at the time. Working orders may still fill. Check holdings and settlement separately.")}</p>
        {!state && <div>{t("当前发送和订单状态未知。", "Current sending and order status unknown.")}</div>}
        {!state && !busy && <button className="ghost" onClick={() => void refresh(proof.id)}>{t("刷新合同状态", "Refresh contract")}</button>}
      </section>}
      {proof && state && !state.stopped && <p role="alert">{t("当前快照与历史停止回执不一致。请核对原服务。",
        "The current snapshot conflicts with the earlier stop receipt. Check the original service.")}</p>}
      {pending && state && <div role="group" className="monitor-confirm">
        {pending.origin && <p>{t("Agent 变更提案，确认前不会执行", "Agent proposal awaiting your confirmation")} · <bdi>{pending.origin}</bdi></p>}
        <strong>{labels[pending.operation]} · {state.account} · {state.strategy}</strong>
        {pending.order && <p>{pending.order.side} · {pending.order.price} · {pending.order.id}</p>}
        <p>{explanations[pending.operation]}</p>
        {pending.operation === "CLOSE_AND_STOP" && state.handoff_protection &&
          <p role="alert">{t("将请求撤销可识别的保护单和减仓挂单，核对余额后再按合同退场。撤单后本机中断可能导致持仓失去保护。", "Eligible protection and reduction orders will be canceled before local exit. An interruption can leave residual positions unprotected.")}</p>}
        <button disabled={busy} onClick={() => void refresh(state.id, pending)}>{t("确认", "Confirm")} {labels[pending.operation]}</button>{" "}
        <button disabled={busy} onClick={() => setPending(undefined)}>{t("返回", "Back")}</button>
      </div>}
      {busy && <p role="status">{t("正在核对…", "Checking…")}</p>}
      {error && <p role="alert">{error}</p>}
      {error && selected === selectedReceipt?.id && selectedReceipt?.desk_activation &&
        <small>{t("请从交易账户栏核对并恢复原服务。", "Check and restore the original service from the account bar.")}</small>}
      {error && selectedReceipt && !selectedReceipt.desk_activation &&
        <button className="ghost" disabled={busy} onClick={() => void refresh(selectedReceipt.id, undefined, true)}>
          {t("重新连接并恢复原服务", "Reconnect and restore service")}
        </button>}
      {state && <>
        <details><summary>{t("提供给 Agent 的操作引用", "Action references to share with an Agent")}</summary>
          <p>{t("只复制需要的引用。分享引用不会授权执行。", "Share only the needed references. No execution authority is granted.")}</p>
          <code style={{ overflowWrap: "anywhere" }}>{JSON.stringify({ id: state.id, revision: state.revision })}</code>
          {state.orders?.filter(order => orderProgress(order, zh).canCancel).map(order => <p key={order.id} style={{ overflowWrap: "anywhere" }}>
            {order.side} · {order.price} <code>{JSON.stringify({ order: order.id, order_revision: order.revision })}</code></p>)}
        </details>
        <p>{state.instrument} · {t("授权截止", "Authorized until")} {state.expires_at}</p>
        {state.personal ? <section role="status">
          <p>{t("个人请求", "Personal request")} <code>{state.personal.request_id}</code></p>
          <strong>{state.personal.liability === "SETTLEMENT_PENDING" ? t("订单终态已确认，结算待补证", "Order closed. Settlement evidence pending")
            : state.personal.liability === "BOOK_SETTLEMENT_DUE" ? t("所属分账有待结算欠款，请核对", "Outstanding balance due on this book")
            : state.personal.liability === "FEE_PENDING" ? t("结算费用待补证", "Settlement fees pending")
            : ["POSSIBLY_SENT", "HANDED_OFF"].includes(state.personal.write) ? t("送达未知，核对前请勿重发", "Delivery unknown. Do not resubmit.")
            : state.personal.request === "EXPIRED" ? t("请求已过期", "Request expired")
            : state.personal.request === "WITHDRAWN" ? t("请求已撤回", "Request withdrawn")
            : state.personal.order === "PARTIALLY_FILLED" ? t("部分成交", "Partially filled")
            : state.personal.request === "WAITING" ? t("已接收，等待核对", "Received. Waiting for verification")
            : state.personal.order === "INSTALLED" ? t("已登记，等待发送", "Registered. Waiting for dispatch")
            : state.personal.request === "REJECTED" ? t("准入拒绝", "Admission refused")
            : state.personal.order === "REJECTED" ? t("场所拒绝", "Venue rejected")
            : state.personal.write === "CONFIRMED" ? t("已发送", "Sent") : state.personal.request}</strong>
          {state.personal.failure ? <p><OrderRefusal order={state.personal} language={language} admission/></p> :
            <p>{state.personal.phase} · {state.personal.reason === "AWAITING_ACCOUNT_SYNC" ? t("账户同步中", "Account sync in progress") : orderLabel(state.personal.reason, language)} · {orderLabel(state.personal.order, language)}</p>}
          {!state.personal.failure && state.personal.state !== "UNKNOWN" && state.personal.detail != null && <p>{JSON.stringify(state.personal.detail)}</p>}
          <p>{t("写出", "Dispatch")} {state.personal.write} · {t("未决责任", "Liabilities")} {liabilityText(state.personal.liability, zh)} · Journal {state.personal.journal_sequence ?? "—"}</p>
          {state.personal.withdraw && <button disabled={busy} onClick={() => setPending({ operation: "WITHDRAW" })}>{labels.WITHDRAW}</button>}
          <button disabled={busy} onClick={() => void refresh(state.id)}>{t("核对原请求", "Refresh request")}</button>
        </section> : <>
          {state.restored && state.ticket_wait && <p role="status">{orderLabel(state.ticket_wait, language)} · {t("本请求尚未发送，请勿重复提交", "This request has not been sent. Do not resubmit.")}</p>}
          <p>{t("快照", "Snapshot")} <Time ms={fromNanoseconds(state.observed_at_ns)} /> · {state.send_control} · {state.lease_active ? t("授权有效", "Lease active") : t("无有效发送租约", "No active lease")}</p>
          {proof && <div style={{ overflowWrap: "anywhere" }}>{t("快照版本", "Snapshot revision")} <code>{state.revision}</code></div>}
          <p>{state.stopped ? t("发送已停止", "Sending stopped") : state.draining ? t("退场中", "Winding down") : state.reducing ? t("已停止开仓", "Reducing only") : t("按合同运行", "Contract policy")}
            {state.draining && " · " + state.exit_phase + " · " + t("已尝试 ", "Attempts ") + state.attempts}
            {state.stopped && state.stop_durable !== true && t(" · 本次快照未确认停止持久化", " · Persistence unconfirmed in this snapshot")}
            {state.reducing && !state.reduction_durable && t(" · 限制持久化未确认", " · Restriction persistence unconfirmed")}
          </p>
          <p>{t("订单", "Orders")} {state.orders_state ?? t("未知", "Unknown")} · {t("未决责任", "Liabilities")} {state.economic_state ?? t("未知", "Unknown")} · {t("策略待核对", "Strategy unknown")} {state.unknown_count ?? "—"} · Journal {state.durable_prefix}{state.journal_blocked && t("（受阻）", " (blocked)")}</p>
          {!state.restored && <p role="alert">{t("账本尚未恢复，持仓与订单未知。", "Restoration incomplete. Positions and orders unknown.")}</p>}
          {state.draining && <p>{state.retirement_verified === true
            ? t("本次快照已核清退场。", "Exit verified at this snapshot.")
            : t("退场尚未核清，请核对持仓、成交和账本。", "Exit unverified. Check holdings, fills and journal.")}</p>}
          {state.restored && <p>{t("持仓", "Positions")} {state.position_count ?? t("未知", "Unknown")}</p>}
          {state.positions?.map((position, index) => <div key={index}>{position.instrument ?? position.asset} · {position.side} {position.quantity}
            {position.margin !== undefined && <> · {t("保证金", "Margin")} {position.margin}</>}</div>)}
          {state.balances?.map(balance => <div key={balance.asset}>{balance.asset} · {t("可用", "Free")} {balance.free} · {t("预留", "Reserved")} {balance.reserved} · {t("待补", "Due")} {balance.settlement_due ?? "0"}</div>)}
          <div className="monitor-actions">
            {state.continuous && <button className="ghost" disabled={busy || !state.restored || state.stopped} onClick={() => setPending({ operation: "STOP_STRATEGY" })}>{labels.STOP_STRATEGY}</button>}
            <button className="ghost" disabled={busy || !contractActionReady(state, "REDUCE_ONLY")} onClick={() => setPending({ operation: "REDUCE_ONLY" })}>{labels.REDUCE_ONLY}</button>
            <button className="ghost" disabled={busy || !contractActionReady(state, "CLOSE_AND_STOP")} onClick={() => setPending({ operation: "CLOSE_AND_STOP" })}>{labels.CLOSE_AND_STOP}</button>
            <button className="ghost danger" disabled={busy || (state.stopped && state.send_control === "PARENT_STOP" && state.stop_durable === true)} onClick={() => setPending({ operation: "EMERGENCY_STOP" })}>{labels.EMERGENCY_STOP}</button>
            <button className="ghost" disabled={busy} onClick={() => void refresh(state.id)}>{t("刷新合同状态", "Refresh contract")}</button>
          </div>
          {!state.exit_supported && <small>{t("合同未批准退场流程，不自动卖出。", "No managed exit approved. No automatic liquidation.")}</small>}
        </>}
        {state.restored && state.order_scope && state.execution_metrics && <p>
          {state.order_scope === "SELECTED_ORDER" ? t("选定订单", "Selected order") : t("活动及选定订单", "Active and selected orders")}
          {" · "}{t("已显示", "Showing")} {state.orders?.length ?? "—"} / {state.execution_metrics.orders ?? "—"}
          {" · "}{t("成交", "Fills")} {state.execution_metrics.fills ?? "—"}
          {" · "}{t("责任未结", "Unresolved")} {state.execution_metrics.unresolved_orders ?? "—"}
          {" · "}{t("待核对", "Unknown")} {state.execution_metrics.unknown_orders ?? "—"}
        </p>}
        {state.orders?.map(order => {
          const { progress, canCancel } = orderProgress(order, zh);
          return <div key={order.id} className="monitor-order" style={{ overflowWrap: "anywhere" }}>
            <div className="monitor-order-line">
              <strong>{order.instrument || "—"}</strong>
              <span>{order.side} @ {order.price ?? "—"}</span>
              <span>{t("已成交", "Filled")} {order.filled ?? "—"}{order.quantity != null && " / " + order.quantity}
                {order.buy_budget && <small>{t("原始预算", "Original budget")} {order.buy_budget.total_pusd} pUSD</small>}
                {order.quote_budget && <small>{t("原始预算", "Original budget")} {order.quote_budget.total} {order.budget_asset}</small>}
              </span>
              <strong>{orderLabel(order.state, language)}</strong>
            </div>
            <p>{order.order_type} {order.time_in_force} {order.position_side} {order.reduce_only && t("只减仓", "Reduce only")}</p>
            {(order.state === "PROVEN_NOT_SENT" || order.state === "REJECTED") &&
              <p><OrderRefusal order={order} language={language}/></p>}
            {transportText(order, zh) && <p>{transportText(order, zh)}</p>}
            {progress && <p>{progress}</p>}
            <p>{liabilityText(order.liability, language === "zh")} · {t("预留资金 / 数量", "Reserved cash / quantity")} {order.reserved_cash ?? "—"} / {order.reserved_qty ?? "—"} · {t("单独预留手续费", "Separate fee hold")} {order.reserved_fee ?? "—"} · {t("已释放", "Released")} {order.released ?? "—"}</p>
            <span className="monitor-order-id">{t("订单编号", "Order ID")} <code>{order.id}</code></span>{" "}
            {canCancel && <button className="ghost" disabled={busy} onClick={() => setPending({ operation: "CANCEL", order })}>{labels.CANCEL}</button>}
          </div>;
        })}
        {state.continuous && <ContractHistory key={state.id} id={state.id} language={language} onContract={onContract}
          receipt={state.product === "PERP" && state.additional_book && state.account === account &&
            selectedReceipt?.account === account && selectedReceipt?.id === state.id ? selectedReceipt : undefined} />}
        {state.truncated && <p>{t("仅展示部分订单。", "Partial order list.")}</p>}
      </>}
    </section>}
  </section>;
}
