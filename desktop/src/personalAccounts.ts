import { useEffect, useState } from "react";
import { useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { FaultError, personalAccounts, type AccountStopEvidence, type PersonalAccountStatus } from "./api";
import { useAutoQuery } from "./refresh";

const SELECTED_KEY = "myrmeon.personal.account.v1";
const SELECTED_EVENT = "myrmeon-personal-account";

export function readSelectedPersonalAccount(): string | null {
  try {
    return localStorage.getItem(SELECTED_KEY);
  } catch {
    return null;
  }
}

export function selectPersonalAccount(account: string | null) {
  try {
    if (account) localStorage.setItem(SELECTED_KEY, account);
    else localStorage.removeItem(SELECTED_KEY);
  } catch {
    // A display preference only. The bridge re-verifies the chosen account.
  }
  window.dispatchEvent(new Event(SELECTED_EVENT));
}

// History is scoped to a registered service in this desktop session. Only a
// new authenticated STATUS can establish the current state after a command.
export type StopHistory = {
  request?: { id: string; pending: boolean; at: number; receipt?: AccountStopEvidence };
  known?: AccountStopEvidence;
};

export const stopHistoryKey = (row: PersonalAccountStatus) =>
  ["personal-stop-history", row.account_id, row.stop_registration] as const;

export function emergencyClosed(value?: AccountStopEvidence | null): value is AccountStopEvidence {
  return value?.emergency === true && value.service_closed === true && value.gateway_closed === true;
}

function reconcileStop(client: QueryClient, row: PersonalAccountStatus): PersonalAccountStatus {
  if (!row.stop_registration) return row;
  const key = stopHistoryKey(row);
  const history = client.getQueryData<StopHistory>(key);
  const observation = row.stop_observation;
  if (emergencyClosed(observation)) {
    if (!history?.known || observation.observed_at_ms >= history.known.observed_at_ms) {
      client.setQueryData<StopHistory>(key, { ...history, known: observation });
    }
  } else if (history?.known && row.service_status !== "needs_review") {
    // Do not let a contradictory report advertise availability or a maintenance release.
    return { ...row, service_status: "control_unavailable", allowed_actions: ["retry"] };
  }
  return row;
}

export function usePersonalAccounts(enabled = true) {
  const client = useQueryClient();
  const auto = useAutoQuery(enabled);
  return useQuery({
    queryKey: ["personal-accounts"],
    queryFn: async () => {
      const data = await personalAccounts();
      return { ...data, accounts: data.accounts.map(row => reconcileStop(client, row)) };
    },
    enabled,
    retry: false,
    ...auto, meta: {...auto.meta, economic: true},
  });
}

// One shared selection across Settings and the Live page. Account queries stay
// read-only; this hook never invokes recovery or sends an order.
export function usePersonalAccountSelection(accounts: { account_id: string }[] | undefined) {
  const [selected, setSelected] = useState<string | null>(readSelectedPersonalAccount);
  useEffect(() => {
    const sync = () => setSelected(readSelectedPersonalAccount());
    window.addEventListener("storage", sync);
    window.addEventListener(SELECTED_EVENT, sync);
    return () => {
      window.removeEventListener("storage", sync);
      window.removeEventListener(SELECTED_EVENT, sync);
    };
  }, []);
  useEffect(() => {
    if (!accounts) return;
    if (selected && accounts.some((row) => row.account_id === selected)) return;
    if (selected) selectPersonalAccount(null);
  }, [accounts, selected]);
  return [selected, selectPersonalAccount] as const;
}

export function databaseNotice(issue: string | null | undefined, language: "zh" | "en") {
  const zh = language === "zh";
  switch (issue) {
    case "RECOVERY_DB_UNREACHABLE":
      return zh ? "本机交易数据库 PostgreSQL 无响应。请先启动原数据库，再重新检查服务。"
        : "Local PostgreSQL is not responding. Start the original database, then check the service again.";
    case "RECOVERY_DB_CONFIG_MISMATCH":
      return zh ? "交易数据库配置不一致。请核对原账本和当前服务使用的数据库。"
        : "Database settings differ. Check the original journal and current service configuration.";
    case "RECOVERY_DB_CONFIG_INVALID":
    case "RECOVERY_CONFIG_UNREADABLE":
      return zh ? "无法读取有效的交易数据库配置。请检查原服务的本机配置。"
        : "Trading database settings are invalid or unreadable. Check the original service configuration.";
    default: return null;
  }
}

// Presentation only. Recovery observations never grant permission to send.
export function isolatedOrders(status: PersonalAccountStatus | undefined) {
  return status?.service_control?.recovery_basis === "ORDER_RESERVES_RETAINED";
}

export function sharedHistoryConflict(status: PersonalAccountStatus | undefined) {
  const review = status?.service_control?.order_isolation;
  return review?.history_shared_conflict === true || review?.shared_dependency === "RECOVERY_SHARED_CONFLICT"
    || (review?.history_status === "CONFLICT" && review.history_shared_conflict !== false);
}

export function independentReviewAvailable(status: PersonalAccountStatus) {
  const control = status.service_control;
  return !sharedHistoryConflict(status) && isolatedOrders(status) && status.service_status === "available"
    && control?.account_sync_ready === true && control.stopped === false && control.gateway_stopped === false
    && control.send_control === "AUTHORIZED" && status.trading_authorized !== false
    && control.active_stop !== "EMERGENCY" && control.active_stop !== "MAINTENANCE"
    && !status.allowed_actions?.includes("resume")
    && !status.market_data_disconnected && control.personal_review_ready === true
    && control.economic_restore_complete === false;
}

export function accountStatusLabel(status: PersonalAccountStatus | undefined, language: "zh" | "en"): string {
  const zh = language === "zh";
  if (status?.service_status === "available" && sharedHistoryConflict(status)) {
    return zh ? "共享账户冲突 · 交易受限" : "Shared account conflict · Trading restricted";
  }
  if (status?.market_data_disconnected && status.service_status === "available") {
    return zh ? "账户已同步 · 行情断开" : "Account synced · Market data disconnected";
  }
  if (status?.service_status === "stopped" && status.detail === "AWAITING_SEND_GRANT") {
    return zh ? "运行中 · 待确认恢复" : "Running · Resume pending";
  }
  if (status?.service_status === "available" && isolatedOrders(status)) {
    return independentReviewAvailable(status)
      ? (zh ? "运行正常 · 可提交新订单" : "Running · New orders can be submitted")
      : (zh ? "运行中 · 交易受限" : "Running · Trading restricted");
  }
  if (status?.service_status === "not_enabled" && status.trading_authorized) return zh ? "已授权" : "Authorized";
  if (status?.detail === "REINITIALIZE_REQUIRED") {
    return zh ? "旧版账户待迁移"
      : "Account migration required";
  }
  if (status?.service_status === "not_enabled" && status.trading_authorized === false) return zh ? "本机仅查看" : "View only on this device";
  return serviceStatusLabel(status?.service_status, language);
}

export function serviceQueryNotice(detail: string | null, language: "zh" | "en") {
  const zh = language === "zh";
  switch (detail) {
    case "CONTROL_EXIT_UNVERIFIED": return zh
      ? "本机服务没有响应，且无法核实上次进程已退出。为避免重复运行，已暂停恢复。请核对上次启动记录。"
      : "The local service did not respond and the previous process may still be running. Check the last startup record before recovery.";
    case "CONTROL_QUERY_TIMEOUT": return zh
      ? "查询本机交易服务超时。请稍后再查，查询不会启动服务。"
      : "The local service check timed out. Try again shortly. Checking does not start the service.";
    case "CONTROL_IDENTITY_UNVERIFIED": return zh
      ? "响应来自未核实的服务实例。请核对原账户和服务绑定，暂时无法恢复。"
      : "The responding service could not be verified. Check the original account binding before recovery.";
    default: return zh
      ? "未取得可信的本机交易服务状态。重新查询只读取状态，不会启动服务。"
      : "No verified local service status. Checking again only reads status and does not start the service.";
  }
}

export function serviceStatusLabel(state: string | undefined, language: "zh" | "en"): string {
  const zh = language === "zh";
  switch (state) {
    case "available": return zh ? "可用" : "Available";
    case "sync_unverified": return zh ? "账户尚未核实" : "Account sync unverified";
    case "offline": return zh ? "原服务未运行" : "Service not running";
    case "control_unavailable": return zh ? "无法确认服务状态" : "Service status unconfirmed";
    case "maintenance_stopped": return zh ? "维护后待恢复" : "Maintenance stop";
    case "emergency_stopped": return zh ? "已紧急停止" : "Emergency stop active";
    case "needs_review": return zh ? "运行中 · 交易受限" : "Running · Trading restricted";
    case "needs_repair": return zh ? "请检查账户设置" : "Check account settings";
    case "stopped": return zh ? "已停止" : "Stopped";
    case "not_enabled": return zh ? "交易服务尚未启用" : "Trading service not set up";
    default: return zh ? "正在核对" : "Checking";
  }
}

export function accountStatusTone(status: PersonalAccountStatus | undefined): string {
  if (status?.market_data_disconnected || sharedHistoryConflict(status)) return "bad";
  if (status?.service_status === "available") return isolatedOrders(status) && !independentReviewAvailable(status) ? "warn" : "ok";
  if (status?.service_status === "not_enabled" && status.trading_authorized) return "ok";
  if (["needs_repair", "needs_review", "emergency_stopped", "stopped", "control_unavailable"].includes(status?.service_status ?? "")) return "bad";
  return "muted";
}

export function accountMarket(row: { venue: string | null; product: string | null }): string {
  return `${row.venue === "binance" ? "Binance" : row.venue === "polymarket" ? "Polymarket" : row.venue} · ${row.product}`;
}

export function faultMessage(error: unknown): string {
  if (error instanceof FaultError) return error.detail || error.code;
  return String(error);
}

const recoveryConflicts = new Map<string, [string, string]>([
    ["EXTERNAL_WALLET_ORDER_UNRESOLVED", ["钱包中有未归属的订单", "Unattributed wallet order"]],
    ["EXTERNAL_SPOT_OBLIGATION_UNRESOLVED", ["有未归属的现货订单", "Unattributed spot order"]],
    ["EXTERNAL_WALLET_FILL_UNRESOLVED", ["钱包中有未归属的成交", "Unattributed wallet fill"]],
    ["WALLET_FILL_INDEX_DISAGREEMENT", ["钱包成交记录不一致", "Wallet fill records disagree"]],
    ["SPOT_OPEN_SET_MISMATCH", ["现货挂单记录不一致", "Open spot order records disagree"]],
    ["SPOT_HISTORY_IDENTITY_CONFLICT", ["现货历史订单标识冲突", "Spot order identities conflict"]],
]);

export function missingEvidenceLabel(evidence: string[] | undefined, language: "zh" | "en", conflicts?: string[]): string {
  const zh = language === "zh";
  const messages = [...new Set(conflicts)].map(code => recoveryConflicts.get(code)?.[zh ? 0 : 1]).filter(Boolean);
  const detail = messages.length ? messages.join(zh ? "。" : ". ") + (zh ? "。" : ".") : "";
  if (!evidence?.length) return detail;
  const names: Record<string, [string, string]> = {
    VENUE_TAPE: ["场所成交 / 终态导出", "venue trade/terminal export"],
    TERMINAL_WITNESS: ["交易所最终订单状态", "final exchange order status"],
    ACCOUNT_WITNESS: ["账户余额 / 持仓快照", "account balance/position snapshot"],
    NATIVE_QUERY_FAILED: ["交易所查询结果", "exchange query result"],
    EXTERNAL_ACCOUNT_WITNESS_REQUIRED: ["账户历史余额、持仓和结算记录", "historical balances, positions and settlements"],
    ORDER_REVIEW_REQUIRED: ["历史订单核对结果", "historical order status"],
    WALLET_FILL_HISTORY_UNVERIFIED: ["钱包成交记录", "wallet fill history"],
    WALLET_OPEN_INVENTORY_UNVERIFIED: ["钱包挂单记录", "wallet open orders"],
    USD_M_HISTORY_UNVERIFIED: ["合约账户历史记录", "futures account history"],
    LOCAL_CLIENT_INVENTORY_UNVERIFIED: ["交易所订单归属记录", "exchange order ownership records"],
  };
  const listed = [...new Set(evidence)].map(name => Object.hasOwn(names, name)
    ? names[name][zh ? 0 : 1] : (zh ? "其他对账资料" : "other reconciliation records"));
  const missing = (zh ? "缺少：" : "Missing: ") + listed.join(zh ? "、" : ", ");
  return [detail, missing].filter(Boolean).join(zh ? "" : " ");
}
