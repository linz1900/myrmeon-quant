import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  fundingStatus, fundingView, type FundingAction, type FundingBook, type FundingRisk, type FundingScope, type FundingOperation, type FundingView,
} from "../../fundingApi";
import type { Language } from "../../i18n";
import { databaseNotice, faultMessage, serviceStatusLabel } from "../../personalAccounts";
import { useEconomicRefresh, useAutoQuery, useRefreshSettings } from "../../refresh";
import { AccountBalance, useBalanceCurrent } from "../AccountBalance";
import { FundingFlow } from "./FundingFlow";
import { allocationTotal, positionExit } from "./FundingForm";
import { FundingPerformance } from "./FundingPerformance";
import { percent, strategyProfit } from "./fundingReturns";
import "./Funding.css";

type Props = {
  scope: FundingScope;
  language: Language;
  controlled?: boolean;
  tradingAuthorized?: boolean;
  credentialRevision?: number | null;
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

function amount(value?: string | null) {
  if (!value || !/^-?\d+(\.\d+)?$/.test(value)) return "—";
  const [units, fraction] = value.split(".");
  return units.replace(/\B(?=(\d{3})+(?!\d))/g, ",") + (fraction ? "." + fraction : "");
}
function Profit({value}: {value: string | null}) {
  const sign = !nonzero(value) ? "flat" : value?.startsWith("-") ? "loss" : "gain";
  return <span className={"fund-profit " + sign}>{amount(value)}</span>;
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
    CONTRACT_BOUND: t("此分账已关联合同。变更本金前，请先核对合同和未结订单。", "This book is linked to a contract. Check the contract and open orders before changing principal."),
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
  return <AccountFunds key={JSON.stringify([environment, account_id, props.controlled, props.credentialRevision, props.strategyId])} {...props}/>;
}

function pendingId(operation?: FundingOperation | null) {
  return operation && ["PENDING", "UNKNOWN", "PARTIAL"].includes(operation.stage) ? operation.operation_id : undefined;
}

function AccountFunds({ scope, language, controlled, credentialRevision, tradingAuthorized, strategyId, onManage, onActivity }: Props) {
  const t: Translate = (zh, en) => language === "zh" ? zh : en;
  const paper = scope.environment === "paper";
  const [selected, select] = useState<string>();
  const [intent, setIntent] = useState<{ action: FundingAction; book?: FundingBook }>();
  const auto = useAutoQuery(true);
  const client = useQueryClient();
  const refreshEconomic = useEconomicRefresh();
  const fundsKey = useMemo(() => ["funding", {environment: scope.environment, account_id: scope.account_id}, controlled, credentialRevision],
    [scope.environment, scope.account_id, controlled, credentialRevision]);
  const receiptKey = ["funding-operation", scope, controlled, credentialRevision];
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
  const snapshot = live ? personal?.account_snapshot : undefined;
  const isClaim = personal?.product === "PREDICTION_CLAIM";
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
  const setupPending = live && tradingAuthorized && personal?.service_status === "not_enabled" && personal.next_step === "CHECK_BINDING";
  const nextStep = {
    REINITIALIZE_REQUIRED: t("本机旧版服务需重新初始化。请先离线备份，核对余额、持仓、挂单和待结算事项。未交易的 Polymarket 账户可在本机账户向导中归档旧服务，保留钱包并重新确认开户。", "Back up your account and check balances, positions, orders and pending settlements. If you’ve never traded on Polymarket, use the account setup wizard to archive the old service and keep your wallet."),
    CHECK_SETTINGS: t("在设置中核对交易账户和凭据。", "Check the account and credentials in Settings."),
    CHECK_BINDING: setupPending
      ? t("首次检查订单或合同时将启动交易服务。", "The trading service starts when you first review an order or contract.")
      : t("请在设置中核对交易账户。", "Review your trading setup in Settings."),
    CHECK_SERVICE: personal?.service_status === "offline"
      ? t("请在设置中恢复账户服务。", "Resume the account service in Settings.")
      : t("请在设置中核对账户服务状态。", "Check the account service in Settings."),
    CHECK_SYNC: t("请核对余额同步，待同步完成后刷新。", "Verify balance synchronization and refresh once complete."),
    CHECK_ACTIVITY: t("请在「我的订单」核对订单与成交。", "Review orders and fills in My orders."),
  };
  const yesNo = (value: boolean | null) => value == null ? "—" : value ? t("是", "Yes") : t("否", "No");
  const grant = view?.grant;
  const inactiveGrant = (grant?.revoked || grant?.expired) && view?.blocked_reasons.includes("GRANT_INACTIVE");
  const issues = view?.blocked_reasons.filter(code => !inactiveGrant || code !== "GRANT_INACTIVE") ?? [];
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
  const verified = !stale && view?.stage === "READY";
  const current = useBalanceCurrent(view?.account_available_until_ms);
  const cashAccount = live && (personal?.product === "SPOT" || isClaim || view?.account_available != null);
  // The read-only fallback carries the credential revision. A full capital
  // view uses its financial revision instead, matched against cash by the bridge.
  const boundRead = !readOnly || (Number.isSafeInteger(credentialRevision) && credentialRevision != null &&
    credentialRevision > 0 && view?.revision === String(credentialRevision) && personal?.connected === true &&
    personal.credential_state === "CONFIGURED" && view.stage === "BLOCKED" &&
    (personal.stopped === true || personal.service_status === "needs_review"));
  const balanceReady = current && boundRead && !stale && !latest.isError && !unresolved && !reconciling;
  const realized = verified ? strategyProfit(books) : null;
  const labels: Record<FundingAction, string> = {
    authorize: t("设置授权", "Set up grant"), renew: grant?.principal_limit_disabled
      ? t("延长授权期限", "Extend grant deadline") : t("调整预算与期限", "Budget and expiry"), revoke: t("撤销授权", "Revoke grant"),
    allocate: t("从 Manual 划入", "Allocate principal"), add: t("从 Manual 追加", "Add principal"),
    split: t("转给其他策略", "Transfer to strategies"), return: t("转回 Manual", "Return to Manual"), exit: t("转回 Manual", "Return to Manual"),
    exit_position: t("归还持仓", "Return holdings"),
    risk_set: t("调整阈值", "Adjust threshold"), risk_disable: t("停用单项", "Disable metric"), risk_resume: t("申请恢复", "Request resumption"), risk_select: t("收紧保护", "Tighten protection"),
    contract_check: t("检查合同", "Check contract"), paper_recovery: t("模拟恢复", "Paper recovery"),
    paper_activate: t("启动持续合同", "Activate continuous contract"), paper_once: t("运行一次", "Run once"),
  };
  const stages: Record<string, string> = {
    UNCHANGED: t("无变更", "Unchanged"), DURABLE: t("已持久记录", "Recorded"), REJECTED: t("已拒绝", "Rejected"),
    STALE: t("已过期", "Expired"), UNKNOWN: t("结果未知", "Unknown outcome"), PENDING: t("等待原操作回执", "Awaiting original receipt"),
    PARTIAL: t("部分完成", "Partially completed"), BLOCKED: t("受限", "Blocked"),
  };
  function action(name: FundingAction, target?: FundingBook, primary = false, label?: string) {
    if (!view || readOnly || (!paper && name.startsWith("paper_"))) return null;
    if (name === "renew" && (grant?.deadline_disabled || grant?.expires_at_ms == null)) return null;
    if (name === "exit_position" && (!controlled || !positionExit(view, target))) return null;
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
        <span>{scope.account_id}{snapshot ? " · " + snapshot.asset : view?.asset && " · " + view.asset}</span>
      </div>
      <div className="toolbar">
        {localTime(view?.observed_at_ms)}
        <button className="ghost" aria-busy={query.isFetching || latest.isFetching}
          onClick={paper ? refreshVisible : refresh}>
          {query.isFetching || latest.isFetching
            ? readOnly ? t("正在核对账户…", "Checking account…") : t("正在核对资金与回执…", "Checking funds and receipts…")
            : t("刷新核对", "Refresh")}
        </button>
        {onManage && <button className="danger" onClick={onManage}>{t("前往紧急停止", "Go to emergency stop")}</button>}
      </div>
    </div>
    {cashAccount && <div className="panel account-balance">
      <AccountBalance language={language} available={balanceReady ? view?.account_available : null}
        asset={view?.asset} details={balanceReady ? view?.account_cash : undefined}/>
      {readOnly && balanceReady && view?.account_available != null
        ? <p className="muted">{personal?.stopped
          ? t("停止仍生效。余额仅供核对，不能下单或划拨。", "STOP is active. This balance is for reference only. Orders and transfers are blocked.")
          : t("账户仍在核对，资金页仅供查看。每笔订单仍需单独核验。", "Account checks are in progress. Funds are read-only. Each order still requires its own checks.")}</p>
        : <p className="muted">{t("手动下单与普通新策略共用余额，按订单预占。专用资金不计入，授权和风控限额另算。",
          "Manual orders and new standard strategies share this balance. Orders reserve funds as needed. Dedicated funds are excluded. Grant and risk limits apply.")}</p>}
    </div>}
    {controlled && <p className="muted">{t("上方状态仅指下单权限。资金操作按当前账户和分账授权分别核验。", "The order status above applies to trading. Funding permissions are checked separately for the account and each book.")}</p>}
    {live && view && !setupPending && (readOnly ? !snapshot && !balanceReady : !cashAccount) && (readOnly
      ? <p className="fund-warning">{t("此账户的资金权限尚未核实或账户类型暂不支持，当前仅可核对状态。", "Status only. Funding permissions are unverified or this account type is unsupported.")}</p>
      : <p className="muted">{t("划拨仅在本账户的分账间移动现金。不会启动策略或下单。", "Transfers move cash between balances on this account. They never start a strategy or place an order.")}</p>)}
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
      {operation.stage !== "UNCHANGED" && <button className="ghost" onClick={refresh}>{t("核对原流程", "Recheck operation")}</button>}
    </details>}
    {personal?.database_issue && <p className="fund-warning" role="alert">{databaseNotice(personal.database_issue, language)}</p>}
    {snapshot && (!readOnly || snapshot.observed_at_ms != null) && <details className="panel" open={!!readOnly}>
      <summary>{t("账户快照", "Account snapshot")} · {snapshot.asset} · {" "}
        <small>{t("账户监测", "Last updated")} · {localTime(snapshot.observed_at_ms ?? undefined)}</small>
      </summary>
      <p className="muted">{readOnly
        ? t("当前服务仅提供账户核对，暂不能分账。", "This service currently allows account checks only. Strategy allocations are unavailable.")
        : t("交易所快照包含专用资金。内部预占和分账请查看账户概览。", "The exchange snapshot includes dedicated funds. See the account overview for internal reserves and books.")}</p>
      {!stale && snapshot.observed_at_ms ? <>
        {!current && <p className="muted">{t("仅供核对上次快照，当前可用余额待确认。", "Historical snapshot only. The current balance is unverified.")}</p>}
        <Numbers rows={[
          [t("交易所可用", "Exchange available"), current ? amount(snapshot.available) : "—"],
          [t("冻结", "Locked"), amount(snapshot.locked)],
          [t("总额", "Total"), amount(snapshot.total)],
          [t("外部挂单本金", "External order principal"), current ? amount(snapshot.external_hold) : "—"],
          [t("外部挂单手续费上限", "External order fee cap"), current ? amount(snapshot.external_fee_bound) : "—"],
          [t("挂单", "Open orders"), snapshot.open_orders],
          [t("外部订单", "External orders"), snapshot.external_count],
          [t("待结算", "Settlement pending"), yesNo(snapshot.settlement_pending)],
        ]}/>
        <details>
          <summary>{isClaim ? t("预测合约资产", "Outcome tokens") : t("其他资产", "Other assets")} · {snapshot.other_assets?.length ?? "—"}</summary>
          {snapshot.other_assets?.map(row => <div key={row.asset}>
            <strong style={{overflowWrap:"anywhere"}}>{row.asset}</strong>
            <Numbers rows={[
              [t("可用", "Available"), current ? amount(row.available) : "—"], [t("冻结", "Locked"), amount(row.locked)],
              [t("总量", "Total"), amount(row.total)],
              [t("外部挂单占用", "External order holds"), current ? amount(row.external_hold) : "—"],
              [t("外部挂单手续费上限", "External order fee cap"), current ? amount(row.external_fee_bound) : "—"],
            ]}/>
          </div>)}
        </details>
        <small>{t("仅列出本次核对覆盖的资产。横线表示数据未知。", "Only assets covered by this check are shown. A dash means unknown.")}</small>
      </> : <p role="status">{t("尚无可核实的账户快照，请核对下方同步状态。", "No verified snapshot. Check the sync status below.")}</p>}
    </details>}
    {personal && <details className="panel" open={!!readOnly || !personal.sync_ready || personal.stopped === true}>
      <summary>{t("账户核对", "Account checks")} · {personal.sync_ready && personal.connected && personal.stopped === false
        ? t("已同步", "Synced") : setupPending ? t("已授权", "Authorized") : serviceStatusLabel(personal.service_status, language)}</summary>
      {(personal.connected != null || personal.sync_ready != null || personal.stopped != null || personal.last_sync_at_ms != null) && <Numbers rows={[
        [t("交易服务已连接", "Trading service connected"), yesNo(personal.connected)],
        [t("同步就绪", "Sync ready"), yesNo(personal.sync_ready)],
        [t("停止生效", "Stop active"), yesNo(personal.stopped)],
        [t("上次同步", "Last sync"), localTime(personal.last_sync_at_ms ?? undefined)],
      ]}/>}
      <div className="toolbar">
        {(!personal.database_issue || personal.next_step !== "CHECK_SERVICE") && nextStep[personal.next_step]}
        {["CHECK_SETTINGS","CHECK_BINDING","CHECK_SERVICE","REINITIALIZE_REQUIRED"].includes(personal.next_step)
          ? <a href="#/settings">{t("打开设置", "Open Settings")}</a>
          : <button className="ghost" onClick={onActivity}>{t("查看交易记录", "View trading records")}</button>}
      </div>
      <details><summary>{t("状态明细", "Status details")}</summary>
        <Numbers rows={[[t("凭据", "Credentials"), personal.credential_state],[t("服务", "Service"), serviceStatusLabel(personal.service_status, language)]]}/>
      </details>
    </details>}
    {view && !readOnly && <>
      {operation?.stage === "DURABLE" && operation.action === "authorize" &&
        <p role="status">{t("资金权限已确认，尚未划款。请核对最新余额后单独确认划拨。","Funding permission recorded. No money moved. Check the refreshed balance and confirm your transfer separately.")}</p>}
      {inactiveGrant && <p role="status">{grant?.revoked
        ? t("授权已撤销，不能再分配或追加资金。闲置资金自动共享，无需手动转回。", "Grant revoked. New allocations and top-ups are disabled. Idle cash returns to the pool automatically.")
        : t("授权已到期，不能再分配或追加资金。", "Grant expired. New allocations and top-ups are disabled.")}</p>}
      {(issues.length > 0 || view.missing_evidence.length > 0) &&
        <details className="fund-warning" open={issues.length > 0}>
          <summary>{t("查看待核事项", "Review missing evidence")}</summary>
          {reasons([...issues, ...view.missing_evidence], t)}
        </details>}
      {grant && strategyId && !paper && !view.strategies.includes(strategyId) &&
        <p className="fund-warning">{t("预选策略不在当前授权范围内，请核对授权。", "The selected strategy is outside this grant. Check its scope.")}</p>}
      <section className="panel">
        <div className="fund-head">
          <h3>{t("账户概览", "Account overview")}</h3>
          <div className="toolbar">
            {strategyId && <span>{t("预选策略", "Selected strategy")} · {strategyId}</span>}
            {action("authorize", undefined, !cashAccount, cashAccount ? labels.authorize : t("给策略分配资金", "Set up strategy funding"))}
            {action("allocate", undefined, !cashAccount, operation?.action === "return" && operation.stage === "DURABLE"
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
        {(!cashAccount || books.length > 0 || grant || view.risk?.day_return_bps != null) && <div className={stale ? "fund-kpi stale" : "fund-kpi"}>
          <Numbers rows={[
            ...(!cashAccount ? [[t("Manual 可用", "Manual free"), verified ? amount(view.manual_free) : "—"] as Row] : []),
            ...(!cashAccount ? [
              [inactiveGrant ? t("未用额度（不可用）", "Unused grant (inactive)") : t("授权余量", "Grant remaining"),
                grant?.principal_limit_disabled ? t("总额上限已关闭","Total cap off") : amount(grant?.remaining)],
              [t("策略在管本金", "Managed principal"), amount(view.managed_principal)],
            ] as Row[] : []),
            [t("策略合计已实现净收益", "Strategy net realized P&L"), <Profit value={realized}/>],
            [t("组合日收益率 · UTC 暂估", "Portfolio daily return · UTC estimate"), stale ? "—" : rate(view.risk?.day_return_bps ?? undefined)],
            ...(!cashAccount ? [[t("符合条件的任务合计可分配", "Total allocatable across eligible Tasks"), verified ? amount(allocationTotal(view)) : "—"] as Row] : []),
          ]}/>
        </div>}
        {grant && <Numbers rows={[
          [cashAccount ? t("策略授权上限", "Strategy grant limit") : t("投入预算", "Funding budget"),
            grant.principal_limit_disabled ? t("总额上限已关闭","Total cap off") : amount(grant.principal_limit)],
          ...(!cashAccount ? [[t("已占额度（含历史亏损）", "Committed, including historical losses"), amount(grant.committed)] as Row] : []),
          [t("到期时间", "Grant expiry"), grant.deadline_disabled ? t("授权不设期限","No grant deadline") : localTime(grant.expires_at_ms)],
          [t("交易范围", "Markets"), grant.instruments?.join(", ")],
          [t("策略范围", "Strategies"), view.strategies.join(", ") || null],
        ]}/>}
        {books.length > 0 && <p className="muted fund-profit-note">{realized == null
          ? t("分账数据尚未全部核实，暂不显示合计。", "The total is unavailable until all strategy books are verified.")
          : t("合计仅含本账户策略分账，不含手单、划拨和未实现损益。", "Includes this account’s strategy books only. Excludes manual trades, transfers and unrealized P&L.")}</p>}
        {(nonzero(view.loss) || nonzero(view.in_transit)) && <div className="fund-warning">
          {nonzero(view.loss) && <span>{t("亏损占额", "Loss held")} {amount(view.loss)} </span>}
          {nonzero(view.in_transit) && <span>{t("在途待到账", "In transit")} {amount(view.in_transit)}</span>}
        </div>}
        <details>
          <summary>{t("额度明细与授权", "Limits and grant")} {grant?.revoked ? t(" · 已撤销", " · Revoked") : grant?.expired && t(" · 已到期", " · Expired")}</summary>
          <Numbers rows={[
            ...(cashAccount ? [
              [t("已划拨本金（含历史亏损）", "Allocated principal including historical losses"), amount(grant?.committed)],
              [t("策略在管本金", "Managed principal"), amount(view.managed_principal)],
              [t("手动分账余额", "Manual book balance"), verified && balanceReady ? amount(view.manual_free) : "—"],
              [t("可划拨至策略分账", "Transferable to strategy books"), verified && balanceReady ? amount(allocationTotal(view)) : "—"],
            ] as Row[] : [[t("资金来源", "Funding source"), view.manual_free == null ? null : "Manual"] as Row]),
            [t("已预留", "Reserved"), amount(view.reserved)],
            [t("待结算", "Settlement due"), amount(view.settlement_due)],
          ]}/>
          {Object.entries(grant?.groups ?? {}).map(([task, group])=><div key={task}>
            {!grant?.shared_budget && <strong>{group.strategies.join(", ")} · {t("分组上限","Group limit")} {group.max_principal} {view.asset} · {cashAccount ? t("已划拨本金","Allocated principal") : t("已占额度","Committed")} {group.committed ?? "—"} {view.asset}</strong>}
            <Numbers rows={[
              [t("允许追加及向已有分账划入","Allow top-ups and transfers into existing books"), yesNo(group.allow_additional_principal)],
              [t("允许在本组名单内调配","Transfers within this group"), yesNo(group.allow_rotation)],
              [t("本组累计名义金额上限", "Cumulative turnover limit"),
                "max_cumulative_notional" in group ? amount(group.max_cumulative_notional)
                  : t("未设额外上限", "No extra limit")],
            ]}/>
          </div>)}
          <div className="toolbar">{action("renew")}{action("revoke")}
            {action("contract_check", undefined, false, t("仅检查分账方案", "Check plan only"))}
          </div>
        </details>
        <details>
          <summary>{t("账户保护", "Account protection")} · {protection(view.risk, t)}
            {view.manual_risk && <> / Manual · {protection(view.manual_risk, t)}</>}</summary>
          <Numbers rows={riskRows(view.risk, t)}/>
          {view.manual_risk && <><h4>{t("Manual 保护", "Manual protection")}</h4>
            <Numbers rows={riskRows(view.manual_risk, t)}/></>}
          <div className="toolbar">{action("risk_set")}{action("risk_disable")}{action("risk_resume")}{action("risk_select")}</div>
        </details>
        </>}
      </section>
      {fixedPaper ? null : view.books.length > 0 ? <div className="fund-layout">
        <section className="panel fund-list">
          <h3>{t("策略分账", "Strategy books")} · {view.books.length}</h3>
          {view.books.map(b => <button key={b.allocation_id} aria-pressed={b === book} onClick={() => select(b.allocation_id)}>
            <strong>{b.strategy_id}</strong><small>{strategyProtection(b.risk, view.risk, t)}</small>
            {!b.account_task_v1 && <>
              <span>{t("本金", "Principal")}</span><b>{amount(b.principal)}</b>
              <span>{t("分账盈余", "Surplus")}</span><b>{amount(b.surplus)}</b>
            </>}
            <span>{t("实际占用", "Deployed")}</span><b>{verified ? amount(b.deployed) : "—"}</b>
            {b.account_task_v1 ? <><span>{t("资金来源", "Funding source")}</span><b>{t("账户余额", "Account balance")}</b></>
              : <><span>{t("账内可用", "Book free")}</span><b>{verified && (!cashAccount || balanceReady) ? amount(b.free) : "—"}</b></>}
            <span>{t("已实现净收益", "Realized net P&L")}</span><b><Profit value={verified ? b.profit : null}/></b>
            {!b.account_task_v1 && <><span>{t("初始本金收益率", "Return on initial principal")}</span><b>{verified ? percent(b.profit, b.initial_principal) : "—"}</b></>}
          </button>)}
        </section>
        {book ? <section className="panel" key={book.allocation_id}>
          <div className="fund-head">
            <h3>{book.strategy_id}</h3>
            <div className="toolbar">
              {action("add", book)}{action("split", book)}{action("return", book)}{action("exit", book)}{action("exit_position", book)}
            </div>
          </div>
          {book.blocked_reasons.length > 0 && <p className="fund-warning">{reasons(book.blocked_reasons, t)}</p>}
          {book.account_task_v1 ? <>
            <p className="muted">{t("下单时从账户余额预占。实际占用包括订单预占和持仓成本。",
              "Orders reserve account funds when placed. Deployed funds include order reserves and the cost of open positions.")}</p>
            <Numbers rows={[
              [t("实际占用", "Deployed"), verified ? amount(book.deployed) : "—"],
              [t("已实现净收益", "Realized net P&L"), <Profit value={verified ? book.profit : null}/>],
              [t("未实现损益 · 未扣退出费", "Unrealized P&L before exit fees"), verified ? amount(book.unrealized_profit) : "—"],
            ]}/>
          </> : <>
          <Numbers rows={[
            [t("最多可追加", "Top-up limit"), amount(book.top_up_limit)],
            [t("可转出总额", "Transferable cash"), amount(book.returnable)],
            [t("净划入", "Net transfers in"), amount(book.net_inflow)],
            [t("已占用资金", "Deployed capital"), amount(book.deployed)],
            [t("分账盈余", "Book surplus"), amount(book.surplus)],
            [t("亏损占额", "Loss held"), amount(book.loss)],
            [t("本分账允许追加和接收划入", "Book allows top-ups and incoming transfers"), yesNo(book.allow_additional_principal ?? null)],
            [t("累计已实现净收益", "Net realized PnL"), <Profit value={verified ? book.profit : null}/>],
            [t("未实现损益 · 未扣退出费", "Unrealized P&L before exit fees"), verified ? amount(book.unrealized_profit) : "—"],
            [t("分账交易上限", "Book trading limit"), amount(book.trading_limit)],
          ]}/>
          <FundingPerformance book={book} view={stale ? {...view,stage:"STALE"} : view} zh={language === "zh"}/>
          </>}
          <details>
            <summary>{t("策略保护", "Strategy protection")} · {strategyProtection(book.risk, view.risk, t)}</summary>
            <Numbers rows={riskRows(book.risk, t)}/>
            <div className="toolbar">{action("risk_set", book)}{action("risk_disable", book)}{action("risk_resume", book)}{action("risk_select", book)}</div>
          </details>
          <details>
            <summary>{t("合同和版本", "Contract and revisions")}</summary>
            <Numbers rows={[
              [t("分组上限", "Group ceiling"), amount(book.task_limit)],
              ...(!book.account_task_v1 ? [[t("分组余量", "Group remaining"), amount(book.task_remaining)] as Row] : []),
              [t("合同", "Contract"), book.contract],
              [t("版本", "Revision"), book.revision],
            ]}/>
            <div className="toolbar">{action("contract_check", book)}{action("paper_activate", book)}{action("paper_once", book)}</div>
          </details>
        </section> : <p role="status">{selected ? t("分账已变化，请重新选择。", "Books changed. Select a book again.")
          : t("预选策略暂无可见分账。可从列表选择其他分账查看。", "No visible book for the selected strategy. Choose a book to inspect it.")}</p>}
      </div> : <p className="muted">{cashAccount
        ? t("暂无策略分账。", "No strategy books.")
        : view.allowed_actions.includes("authorize")
        ? t("首次分配先审核授权。授权不会划款或启动策略。", "Review the first grant before allocating. Approval does not move funds or start a strategy.")
        : t("暂无可见分账。", "No visible strategy books.")}</p>}
      {intent && <FundingFlow controlled={controlled} language={language} scope={scope} view={view} action={intent.action}
        stale={stale || latest.isError || Boolean(allocation && !target) || Boolean(unresolved && intent.action !== "contract_check")}
        book={target ?? intent.book} strategyId={intent.book?.strategy_id ?? (["allocate","authorize","contract_check"].includes(intent.action) ? strategyId : undefined)}
        latest={operation} onClose={() => setIntent(undefined)} onRefresh={afterSubmit} checkReceipt={checkReceipt}/>}
    </>}
  </section>;
}
