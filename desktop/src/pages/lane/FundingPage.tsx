import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  fundingStatus, fundingView, type FundingAction, type FundingBook, type FundingRisk, type FundingScope, type FundingOperation, type FundingView,
} from "../../fundingApi";
import type { Language } from "../../i18n";
import { faultMessage } from "../../personalAccounts";
import { useEconomicRefresh, useAutoQuery, useRefreshSettings } from "../../refresh";
import { FundingFlow } from "./FundingFlow";
import "./Funding.css";

type Props = {
  scope: FundingScope;
  language: Language;
  controlled?: boolean;
  strategyId?: string;
  onActivity?: () => void;
  onManage?: () => void;
};
type Translate = (zh: string, en: string) => string;
type Row = [string, ReactNode];

function Numbers({ rows }: { rows: Row[] }) {
  return <dl className="fund-numbers">{rows.map(([label, value]) =>
    <div key={label}><dt>{label}</dt><dd>{value ?? "—"}</dd></div>
  )}</dl>;
}

// Preserve all reported decimal places without converting cash to floating point.
function amount(value?: string | null) {
  if (!value || !/^-?\d+(\.\d+)?$/.test(value)) return "—";
  const [units, fraction] = value.split(".");
  return units.replace(/\B(?=(\d{3})+(?!\d))/g, ",") + (fraction ? "." + fraction : "");
}
function nonzero(value?: string | null) {
  return Boolean(value && /[1-9]/.test(value));
}
function rate(bps?: number) {
  return bps == null ? "—" : (bps / 100) + "%";
}
function localTime(ms?: number) {
  if (!ms || !Number.isFinite(new Date(ms).getTime())) return "—";
  const date = new Date(ms);
  return <time dateTime={date.toISOString()} title={date.toISOString()}>{date.toLocaleString()}</time>;
}
function protection(risk: FundingRisk | undefined, t: Translate) {
  if (risk?.latched) return t("保护锁定", "Protection locked");
  if (risk?.restricted) return t("受限", "Restricted");
  if (risk?.fresh === false) return t("估值已过期", "Valuation expired");
  if (risk?.configured === false) return t("未设置保护", "No policy set");
  if (!risk?.fresh || risk.latched == null || risk.restricted == null) return t("待核对", "Unverified");
  return t("未锁定", "Unlocked");
}
function strategyProtection(risk: FundingRisk | undefined, account: FundingRisk | undefined, t: Translate) {
  const local = protection(risk, t);
  if (account?.latched) return t("账户保护锁定", "Account protection locked") + t(" · 策略", " · Strategy ") + local;
  if (account?.restricted) return t("账户受限", "Account restricted") + t(" · 策略", " · Strategy ") + local;
  return local;
}
function riskRows(risk: FundingRisk | undefined, t: Translate): Row[] {
  return [
    [t("保护状态", "Protection"), protection(risk, t)],
    [t("独立限制", "Independent restriction"), risk?.restricted == null ? null : risk.restricted ? t("有", "Yes") : t("无", "No")],
    [t("当日净亏损", "Net daily loss"), amount(risk?.net_daily_loss)],
    [t("日亏损阈值", "Daily loss threshold"), amount(risk?.daily_loss)],
    [t("当前回撤", "Drawdown"), rate(risk?.current_drawdown_bps)],
    [t("回撤阈值", "Drawdown threshold"), rate(risk?.drawdown_bps)],
    [t("权益", "Equity"), amount(risk?.equity)],
    [t("估值时间", "Valued at"), localTime(Number(risk?.valuation_at_ns) / 1e6)],
    [t("估值状态", "Valuation"), risk?.fresh ? t("已核验", "Verified") : risk?.fresh === false
      ? t("已过期", "Expired") : risk?.configured === false ? t("未设置保护", "No policy set") : t("待核验", "Unverified")],
    [t("风控版本", "Risk revision"), risk?.revision],
  ];
}
function reasons(codes: string[], t: Translate) {
  const messages: Record<string, string> = {
    CAPITAL_UNAVAILABLE: t("资金服务不可用，请检查原服务后刷新。", "Check the capital service and refresh."),
    RISK_UNAVAILABLE: t("保护状态未知，请核对风控服务。", "Check the risk service for current protections."),
    UNVERIFIED_SCOPE: t("权限范围未核实，请检查账户与授权。", "Verify the account and grant scope."),
    PENDING_JOURNAL: t("有未决操作，请核对原回执。", "Check the original receipt for the pending operation."),
    GRANT_INACTIVE: t("授权未生效，请核对授权范围与有效期。", "Check the inactive grant’s scope and expiry."),
    RECONCILE_REQUIRED: t("请核对未结订单、费用和余额。", "Reconcile open orders, fees and balances."),
    RISK_RESTRICTED: t("保护限制生效，请查看保护详情。", "Review the active restrictions in protection details."),
    STALE_VALUATION: t("估值已过期，请刷新核对。", "The valuation has expired. Refresh to verify."),
    MISSING_TOTALS: t("账户汇总不完整，请刷新核对。", "Refresh to verify incomplete account totals."),
    MISSING_LIMIT: t("上限未知，请核对授权。", "Check the grant for missing limits."),
  };
  return [...new Set(codes)].map(code => messages[code] ?? code).join(" · ");
}

export function FundingPage(props: Props) {
  const { environment, account_id } = props.scope;
  return <AccountFunds key={JSON.stringify([environment, account_id, props.controlled, props.strategyId])} {...props}/>;
}

// A personal Live account can only review principal movements. Trading,
// strategy activation and risk delegation have separate approval paths.
const personalActions: ReadonlySet<FundingAction> = new Set([
  "authorize", "renew", "revoke", "allocate", "add", "split", "return", "exit",
]);

function pendingId(operation?: FundingOperation | null) {
  return operation && ["PENDING", "UNKNOWN", "PARTIAL"].includes(operation.stage) ? operation.operation_id : undefined;
}

function AccountFunds({ scope, language, controlled, strategyId, onManage, onActivity }: Props) {
  const t: Translate = (zh, en) => language === "zh" ? zh : en;
  const paper = scope.environment === "paper";
  const [selected, select] = useState<string>();
  const [intent, setIntent] = useState<{ action: FundingAction; book?: FundingBook }>();
  const auto = useAutoQuery(true);
  const client = useQueryClient();
  const refreshEconomic = useEconomicRefresh();
  const fundsKey = useMemo(() => ["funding", {environment: scope.environment, account_id: scope.account_id}, controlled],
    [scope.environment, scope.account_id, controlled]);
  const receiptKey = ["funding-operation", scope, controlled];
  const query = useQuery({
    queryKey: fundsKey, retry: false, gcTime: 0, ...auto, meta: {...auto.meta, economic: true},
    queryFn: async ({ client, queryKey }) => {
      const previous = client.getQueryData<FundingView>(queryKey)?.operation;
      const id = paper ? pendingId(previous) : undefined;
      const response = await fundingView(scope, id);
      if (id && (response.operation?.operation_id !== id || response.operation.action !== previous?.action)) {
        throw new Error("FUNDING_RECEIPT_UNVERIFIED");
      }
      if (response.environment !== scope.environment || response.account_id !== scope.account_id) {
        throw new Error("FUNDING_SCOPE_MISMATCH");
      }
      // A service outage should not replace a verified snapshot with empty balances.
      if (controlled && response.blocked_reasons.includes("CAPITAL_UNAVAILABLE") && client.getQueryData(queryKey)) {
        throw new Error("CAPITAL_UNAVAILABLE");
      }
      return response;
    },
  });
  const view = query.data;
  const personal = view?.personal;
  const live = !paper && !controlled;
  const readOnly = live && (!personal || !!view?.blocked_reasons.includes("LIVE_FUNDING_READ_ONLY"));
  const separateReceipt = !paper && !readOnly;
  const receiptAuto = useAutoQuery(separateReceipt);
  const latest = useQuery({
    queryKey: receiptKey, retry: false, gcTime: 0,
    ...receiptAuto, enabled: separateReceipt,
    queryFn: async ({ client, queryKey }): Promise<FundingOperation | null> => {
      const id = pendingId(client.getQueryData<FundingOperation | null>(queryKey));
      const receipt = await fundingStatus(scope, id);
      if (id && receipt?.operation_id !== id) throw new Error("FUNDING_RECEIPT_UNVERIFIED");
      return receipt;
    },
  });
  const afterSubmit = (row: FundingOperation) => {
    // Discard pre-submit reads, including late responses after closing the dialog.
    if (paper) {
      if (!client.getQueryState(fundsKey)) return;
      void client.cancelQueries({queryKey: fundsKey, exact: true});
      client.setQueryData<FundingView>(fundsKey, old => old && {...old, operation: row});
      // Read records after the decision snapshot, not in parallel with an early ARMED reply.
      void query.refetch({cancelRefetch:false}).then(() => refreshEconomic(fundsKey));
      return;
    }
    if (!client.getQueryState(receiptKey)) return;
    void client.cancelQueries({queryKey: receiptKey, exact: true});
    client.setQueryData(receiptKey, row);
    void refreshEconomic();
  };
  const checkReceipt = async (id: string) => {
    if (paper && query.data?.operation?.operation_id === id) {
      const next = await query.refetch({cancelRefetch:false, throwOnError:true});
      void refreshEconomic(fundsKey);
      return next.data?.operation;
    }
    const cached = client.getQueryData<FundingOperation>(receiptKey);
    const row = pendingId(cached) === id
      ? (await latest.refetch({cancelRefetch:false, throwOnError:true})).data
      : await fundingStatus(scope, id);
    if (row?.operation_id === id) void refreshEconomic();
    return row;
  };
  const refresh = () => {
    void query.refetch({cancelRefetch:false});
    if (separateReceipt) void latest.refetch({cancelRefetch:false});
  };
  const nextStep = {
    CHECK_SETTINGS: t("在设置中核对交易账户和凭据。", "Check the account and credentials in Settings."),
    CHECK_BINDING: t("请在交易账户设置中核对原绑定。", "Verify the existing binding in account settings."),
    CHECK_SERVICE: t("请核对原账户服务，恢复连接后刷新。", "Check the original account service, reconnect and refresh."),
    CHECK_SYNC: t("请核对余额同步，待同步完成后刷新。", "Verify balance synchronization and refresh once complete."),
    CHECK_ACTIVITY: t("请在交易记录中核对订单与成交。", "Review orders and fills in Activity."),
  };
  const yesNo = (value: boolean | null) => value == null ? "—" : value ? t("是", "Yes") : t("否", "No");
  const grant = view?.grant;
  const books = view?.books ?? [];
  const book = selected ? books.find(b => b.allocation_id === selected)
    : strategyId ? books.find(b => b.strategy_id === strategyId) : books[0];
  // A disconnected account may still return a verified local receipt.
  const operation = !separateReceipt ? view?.operation : (latest.data ?? view?.operation);
  const unresolved = pendingId(operation);
  const reconciling = view?.stage === "PENDING" ||
    (operation?.stage === "DURABLE" && view?.blocked_reasons.includes("RECONCILE_REQUIRED"));
  const awaiting = unresolved ?? (reconciling ? operation?.operation_id ?? "journal" : undefined);
  const { suspended, refreshVisible } = useRefreshSettings();
  const fixedPaper = paper && view?.paper_fixed_cap != null;
  const checks = useRef({ id: awaiting, count: 0 });
  const { refetch: readFunds } = query;
  const { refetch: readReceipt } = latest;
  // Follow a pending receipt by its original ID, even with periodic refresh off.
  // The retry budget belongs to this operation, including across visibility changes.
  useEffect(() => {
    if (checks.current.id !== awaiting) checks.current = { id: awaiting, count: 0 };
    if (!awaiting || suspended) return;
    let stopped = false;
    let timer: number | undefined;
    let reading = false;
    const schedule = () => {
      if (stopped || reading || document.hidden || checks.current.count >= 4) return;
      timer = window.setTimeout(async () => {
        if (stopped || document.hidden) return;
        reading = true;
        checks.current.count++;
        if (unresolved && separateReceipt) {
          const next = await readReceipt({cancelRefetch:false});
          if (!stopped && next.isSuccess && next.data?.operation_id === unresolved &&
              next.data.stage !== operation?.stage) void refreshEconomic();
        } else {
          const next = await readFunds({cancelRefetch:false});
          if (paper && !stopped && unresolved && next.isSuccess &&
              next.data.operation?.operation_id === unresolved && next.data.operation.stage !== operation?.stage) {
            void refreshEconomic(fundsKey);
          }
        }
        reading = false;
        schedule();
      }, 1500 * 2 ** checks.current.count);
    };
    const visibility = () => { window.clearTimeout(timer); schedule(); };
    schedule();
    document.addEventListener("visibilitychange", visibility);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [awaiting, unresolved, separateReceipt, suspended, readFunds, readReceipt, operation?.stage, refreshEconomic, paper, fundsKey]);
  const stale = query.isError || view?.stage === "STALE";
  const labels: Record<FundingAction, string> = {
    authorize: t("设置授权", "Set up grant"), renew: t("续期", "Renew"), revoke: t("撤销授权", "Revoke grant"),
    allocate: t("分配本金", "Allocate principal"), add: t("追加本金", "Add principal"),
    split: t("拆分", "Split"), return: t("退回本金", "Return principal"), exit: t("全部退出", "Exit book"),
    profit_policy: t("复投政策", "Profit policy"), settle: t("结算利润", "Settle profit"),
    risk_set: t("设置保护", "Set protection"), risk_select: t("收紧保护", "Tighten protection"),
    contract_check: t("检查合同", "Check contract"), paper_recovery: t("模拟恢复", "Paper recovery"),
    paper_activate: t("启动持续合同", "Activate continuous contract"), paper_once: t("运行一次", "Run once"),
  };
  const stages: Record<string, string> = {
    DURABLE: t("已持久记录", "Recorded"), REJECTED: t("已拒绝", "Rejected"),
    STALE: t("已过期", "Expired"), UNKNOWN: t("结果未知", "Unknown outcome"), PENDING: t("等待原操作回执", "Awaiting original receipt"),
    PARTIAL: t("部分完成", "Partially completed"), BLOCKED: t("受限", "Blocked"),
  };
  function action(name: FundingAction, target?: FundingBook, primary = false, label?: string) {
    if (!view || readOnly || (live && !personalActions.has(name)) || (!paper && name.startsWith("paper_"))) return null;
    const allowed = target?.allowed_actions ?? view.allowed_actions;
    if (!allowed.includes(name)) return null;
    return <button key={name} className={primary ? "fund-primary" : "ghost"}
      disabled={stale || (separateReceipt && (latest.isPending || latest.isError)) || (!!unresolved && name !== "contract_check")}
      onClick={() => setIntent({action: name, book: target})}>{label ?? labels[name]}</button>;
  }
  const allocation = intent?.book?.allocation_id;
  const target = allocation ? view?.books.find(b => b.allocation_id === allocation) : undefined;
  return <section className="funding" aria-label={t("资金与风控", "Funds & risk")}>
    <div className="fund-head">
      <div className="toolbar">
        <strong className={paper ? "badge badge-paper" : "badge badge-live"}>
          {paper ? t("模拟", "Paper") : controlled ? t("受控实盘", "Controlled live") : t("实盘", "Live")}
        </strong>
        <h2>{t("资金与风控", "Funds & risk")}</h2>
        <span>{scope.account_id}{view?.asset && " · " + view.asset}</span>
      </div>
      <div className="toolbar">
        {localTime(view?.observed_at_ms)}
        <button className="ghost" aria-busy={query.isFetching || latest.isFetching}
          onClick={paper ? refreshVisible : refresh}>
          {query.isFetching || latest.isFetching
            ? t("正在核对资金与回执…", "Checking funds and receipts…")
            : t("刷新核对", "Refresh")}
        </button>
        {onManage && <button className="danger" onClick={onManage}>{t("前往紧急停止", "Go to emergency stop")}</button>}
      </div>
    </div>
    {controlled && <p className="muted">{t("上方状态仅指下单权限。资金操作按当前账户和分账授权分别核验。", "The order status above applies to trading. Funding permissions are checked separately for the account and each book.")}</p>}
    {live && view && (readOnly
      ? <p className="fund-warning">{t("此账户的资金权限尚未核实或账户类型暂不支持，当前仅可核对状态。", "Status only. Funding permissions are unverified or this account type is unsupported.")}</p>
      : <p className="muted">{t("实盘本金操作会改变手动账户和策略分账的可用额度。分配不会启动策略或下单。", "Live principal transfers affect available funds in the manual and strategy books. Allocation does not start a strategy or place an order.")}</p>)}
    {query.isPending && <p role="status">{t("正在核对资金…", "Checking funds…")}</p>}
    {stale && <div role="alert" className="fund-warning">
      {view ? t("以下为上次快照，不能作为当前可用余额。", "Last snapshot only. Balances are stale.") : null}
      {t("请检查账户连接和本机控制权限后刷新。", "Check the account connection and local control permissions, then refresh.")}
      {query.error && <small>{faultMessage(query.error)}</small>}
    </div>}
    {!readOnly && latest.isError && <p role="alert">{t("无法核实最新回执，请刷新核对原操作。", "Latest receipt unavailable. Refresh to verify the original operation.")}</p>}
    {reconciling && !unresolved && !stale && <p role="status">{view?.stage === "PENDING"
      ? t("资金变动尚待日志确认。", "Waiting for the journal to confirm the balance change.")
      : t("操作已记录，余额、费用和未结订单仍待核对。", "Operation recorded. Balances, fees and open orders still need reconciliation.")}</p>}
    {operation && <details className={unresolved ? "fund-warning" : "fund-receipt"} open={!!unresolved}>
      <summary>{t("查看最近回执", "Latest receipt")} · {labels[operation.action] ?? operation.action} · {stages[operation.stage] ?? operation.stage}</summary>
      {unresolved && <p>{t("请刷新核对原流程，勿重复提交。", "Refresh the original operation. Do not resubmit.")}</p>}
      <p>{operation.message}</p>
      <code>{operation.operation_id}</code>
      {operation.command_ids.filter(id => id !== operation.operation_id).map(id => {
        const stage = operation.steps?.find(s => s.command_id === id)?.stage;
        return <div key={id}>{id} · {stage ? stages[stage] ?? stage : "—"}</div>;
      })}
      <small>{t("提交回执不能证明订单已成交。", "A submission receipt does not confirm a fill.")}</small>
      <button className="ghost" onClick={refresh}>{t("核对原流程", "Recheck operation")}</button>
    </details>}
    {personal && <details className="panel" open={!!readOnly || !personal.sync_ready || personal.stopped === true}>
      <summary>{t("账户核对", "Account checks")} · {personal.sync_ready && personal.connected && personal.stopped === false
        ? t("已同步", "Synced") : t("查看状态", "Check status")}</summary>
      <Numbers rows={[
        [t("原服务已连接", "Service connected"), yesNo(personal.connected)],
        [t("同步就绪", "Sync ready"), yesNo(personal.sync_ready)],
        [t("停止生效", "Stop active"), yesNo(personal.stopped)],
        [t("上次同步", "Last sync"), localTime(personal.last_sync_at_ms ?? undefined)],
      ]}/>
      <div className="toolbar">
        {nextStep[personal.next_step]}
        {personal.next_step === "CHECK_SETTINGS" || personal.next_step === "CHECK_BINDING"
          ? <a href="#/settings">{t("打开设置", "Open Settings")}</a>
          : <button className="ghost" onClick={onActivity}>{t("查看交易记录", "View activity")}</button>}
      </div>
      <details><summary>{t("状态明细", "Status details")}</summary>
        <Numbers rows={[[t("凭据", "Credentials"), personal.credential_state],[t("服务", "Service"), personal.service_status]]}/>
      </details>
    </details>}
    {view && !readOnly && <>
      {(view.blocked_reasons.length > 0 || view.missing_evidence.length > 0) &&
        <details className="fund-warning" open={view.blocked_reasons.length > 0}>
          <summary>{t("查看待核事项", "Review missing evidence")}</summary>
          {reasons([...view.blocked_reasons, ...view.missing_evidence], t)}
        </details>}
      {grant && strategyId && !paper && !view.strategies.includes(strategyId) &&
        <p className="fund-warning">{t("预选策略不在当前授权范围内，请核对授权。", "The selected strategy is outside this grant. Check its scope.")}</p>}
      <section className="panel">
        <div className="fund-head">
          <h3>{t("账户概览", "Account overview")}</h3>
          <div className="toolbar">
            {strategyId && <span>{t("预选策略", "Selected strategy")} · {strategyId}</span>}
            {action("authorize", undefined, true, t("给策略分配资金", "Set up strategy funding"))}
            {action("allocate", undefined, true, operation?.action === "return" && operation.stage === "DURABLE"
              ? t("分配给其他策略", "Allocate to another strategy") : undefined)}
            {paper && !readOnly && view.approvals?.length === 0
              ? <button className="ghost" disabled>{labels.paper_recovery} · {t("无匹配审批", "No matching approval")}</button>
              : action("paper_recovery")}
            {action("paper_once", undefined, false, t("运行预备合同一次", "Run prepared contract once"))}
          </div>
        </div>
        {fixedPaper ? <p>{t("模拟本金上限", "Simulation capital limit")} · {view.paper_fixed_cap} {view.asset}
          <br/>{t("此合同使用固定模拟本金，不适用分账和追加额度。余额和成交请查看下方交易记录。",
            "This contract uses fixed simulation capital. Allocations and top-ups do not apply. See trading records below for balances and fills.")}</p> : <>
        <div className={stale ? "fund-kpi stale" : "fund-kpi"}>
          <Numbers rows={[
            [t("手动可用", "Manual free"), amount(view.manual_free)],
            [t("策略在管本金", "Managed principal"), amount(view.managed_principal)],
            [t("本次最多可分", "Allocatable now"), stale ? "—" : amount(view.allocatable)],
          ]}/>
        </div>
        {(nonzero(view.loss) || nonzero(view.in_transit)) && <div className="fund-warning">
          {nonzero(view.loss) && <span>{t("亏损占额", "Loss held")} {amount(view.loss)} </span>}
          {nonzero(view.in_transit) && <span>{t("在途待到账", "In transit")} {amount(view.in_transit)}</span>}
        </div>}
        <details>
          <summary>{t("额度明细与授权", "Limits and grant")} {grant?.revoked && t(" · 已撤销", " · Revoked")}</summary>
          <Numbers rows={[
            [t("资金来源", "Funding source"), view.manual_free == null ? null : t("手动账户", "Manual account")],
            [t("已预留", "Reserved"), amount(view.reserved)],
            [t("待结算", "Settlement due"), amount(view.settlement_due)],
            [t("授权上限", "Grant limit"), amount(grant?.principal_limit)],
            [t("授权余量", "Grant remaining"), amount(grant?.remaining)],
            [t("最高复投", "Maximum reinvestment"), rate(grant?.max_reinvest_bps)],
            [t("到期时间", "Grant expiry"), localTime(grant?.expires_at_ms)],
            [t("授权编号", "Grant ID"), grant?.grant_id],
            [t("资金版本", "Financial revision"), view.revision || null],
            [t("策略范围", "Strategies"), view.strategies.join(", ") || null],
            [t("任务范围", "Tasks"), view.tasks.join(", ") || null],
          ]}/>
          <div className="toolbar">{action("renew")}{action("revoke")}
            {action("contract_check", undefined, false, t("仅检查分账方案", "Check plan only"))}
          </div>
        </details>
        <details>
          <summary>{t("账户保护", "Account protection")} · {protection(view.risk, t)}</summary>
          <Numbers rows={riskRows(view.risk, t)}/>
          <div className="toolbar">{action("risk_set")}{action("risk_select")}</div>
        </details>
        </>}
      </section>
      {fixedPaper ? null : view.books.length > 0 ? <div className="fund-layout">
        <section className="panel fund-list">
          <h3>{t("策略分账", "Strategy books")} · {view.books.length}</h3>
          {view.books.map(b => <button key={b.allocation_id} aria-pressed={b === book} onClick={() => select(b.allocation_id)}>
            <strong>{b.strategy_id}</strong><small>{strategyProtection(b.risk, view.risk, t)}</small>
            <span>{t("本金", "Principal")}</span><b>{amount(b.principal)}</b>
            <span>{t("可用复投", "Reinvested")}</span><b>{amount(b.reinvested)}</b>
            <span>{t("实际占用", "Committed")}</span><b>{amount(b.committed)}</b>
            <span>{t("账内可用", "Book free")}</span><b>{amount(b.free)}</b>
          </button>)}
        </section>
        {book ? <section className="panel" key={book.allocation_id}>
          <div className="fund-head">
            <h3>{book.strategy_id}</h3>
            <div className="toolbar">
              {action("add", book)}{action("return", book)}{action("exit", book)}
            </div>
          </div>
          {book.blocked_reasons.length > 0 && <p className="fund-warning">{reasons(book.blocked_reasons, t)}</p>}
          <Numbers rows={[
            [t("最多可追加", "Top-up limit"), amount(book.top_up_limit)],
            [t("可退本金", "Returnable principal"), amount(book.returnable)],
            [t("其他现金", "Other cash"), amount(book.other_cash)],
            [t("亏损占额", "Loss held"), amount(book.loss)],
            [t("任务上限", "Task ceiling"), amount(book.task_limit)],
            [t("任务余量", "Task remaining"), amount(book.task_remaining)],
            [t("受保护留存", "Protected retained"), amount(book.retained)],
          ]}/>
          <details>
            <summary>{t("利润与复投", "Profit and reinvestment")}</summary>
            <Numbers rows={[
              [t("净利", "Net profit"), amount(book.profit)],
              [t("利润高水位", "High-water mark"), amount(book.profit_high_water)],
              [t("实际复投", "Actual reinvestment"), book.schedule === "UNSET" ? t("未设置", "Unset") : rate(book.reinvest_bps)],
              [t("最高复投", "Grant maximum"), rate(grant?.max_reinvest_bps)],
              [t("结算周期", "Settlement interval"), book.schedule === "UNSET" ? t("未设置", "Unset")
                : book.schedule === "MANUAL" ? t("仅手动", "Manual only")
                : book.schedule === "PERIODIC" && book.period_ms ? book.period_ms + " ms" : t("待核对", "Unverified")],
              [t("下次计划结算", "Next scheduled settlement"), book.schedule === "PERIODIC" ? localTime(book.next_due_ms)
                : book.schedule ? t("无排期", "Not scheduled") : t("待核对", "Unverified")],
              [t("上次结算序号", "Last settlement sequence"), book.settlement_sequence === "0"
                ? t("尚未结算", "No settlement yet") : book.settlement_sequence ?? t("待核对", "Unverified")],
            ]}/>
            <div className="toolbar">{action("profit_policy", book)}{action("settle", book)}</div>
          </details>
          <details>
            <summary>{t("策略保护", "Strategy protection")} · {strategyProtection(book.risk, view.risk, t)}</summary>
            <Numbers rows={riskRows(book.risk, t)}/>
            <div className="toolbar">{action("risk_set", book)}{action("risk_select", book)}</div>
          </details>
          <details>
            <summary>{t("合同和版本", "Contract and revisions")}</summary>
            <Numbers rows={[
              [t("分账编号", "Book ID"), book.allocation_id],
              [t("任务", "Task"), book.task_id],
              [t("合同", "Contract"), book.contract],
              [t("版本", "Revision"), book.revision],
            ]}/>
            <div className="toolbar">{action("contract_check", book)}{action("paper_activate", book)}{action("paper_once", book)}</div>
          </details>
          {book.allowed_actions.includes("split") && <details>
            <summary>{t("更多", "More")}</summary>{action("split", book)}
          </details>}
        </section> : <p role="status">{selected ? t("分账已变化，请重新选择。", "Books changed. Select a book again.")
          : t("预选策略暂无可见分账。可从列表选择其他分账查看。", "No visible book for the selected strategy. Choose a book to inspect it.")}</p>}
      </div> : <p className="muted">{view.allowed_actions.includes("authorize")
        ? t("首次分配先审核授权。授权不会划款或启动策略。", "Review the first grant before allocating. Approval does not move funds or start a strategy.")
        : t("暂无可见分账。", "No visible strategy books.")}</p>}
      {intent && <FundingFlow controlled={controlled} language={language} scope={scope} view={view} action={intent.action}
        stale={stale || latest.isError || Boolean(allocation && !target) || Boolean(unresolved && intent.action !== "contract_check")}
        book={target ?? intent.book} strategyId={intent.book?.strategy_id ?? (["allocate","authorize","contract_check"].includes(intent.action) ? strategyId : undefined)}
        latest={operation} onClose={() => setIntent(undefined)} onRefresh={afterSubmit} checkReceipt={checkReceipt}/>}
    </>}
  </section>;
}
