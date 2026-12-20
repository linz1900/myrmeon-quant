import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { FaultError, personalAccounts, type PersonalAccountStatus } from "./api";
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

export function usePersonalAccounts(enabled = true) {
  const auto = useAutoQuery(enabled);
  return useQuery({
    queryKey: ["personal-accounts"],
    queryFn: personalAccounts,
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

export function accountStatusLabel(status: PersonalAccountStatus | undefined, language: "zh" | "en"): string {
  const zh = language === "zh";
  switch (status?.service_status) {
    case "available": return zh ? "可用" : "Available";
    case "sync_unverified": return zh ? "账户尚未核实" : "Account sync unverified";
    case "offline": return zh ? "原服务未运行" : "Service not running";
    case "control_unavailable": return zh ? "无法确认服务状态" : "Service status unconfirmed";
    case "maintenance_stopped": return zh ? "维护后待恢复" : "Maintenance stop";
    case "emergency_stopped": return zh ? "已紧急停止" : "Emergency stop active";
    case "needs_review": return zh ? "需核对成交或库存" : "Review required";
    case "needs_repair": return zh ? "已有绑定待修复" : "Binding needs repair";
    case "stopped": return zh ? "已停止" : "Stopped";
    case "not_enabled": return zh ? "仅查看 · 尚未启用交易" : "View only · trading not enabled";
    default: return zh ? "正在核对" : "Checking";
  }
}

export function accountStatusTone(status: PersonalAccountStatus | undefined): string {
  if (status?.service_status === "available") return "ok";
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

export function missingEvidenceLabel(evidence: string[] | undefined, language: "zh" | "en"): string {
  if (!evidence?.length) return "";
  const zh = language === "zh";
  const names: Record<string, [string, string]> = {
    VENUE_TAPE: ["场所成交 / 终态导出", "venue trade/terminal export"],
    TERMINAL_WITNESS: ["场所终态证据", "venue terminal witness"],
    ACCOUNT_WITNESS: ["账户余额 / 持仓快照", "account balance/position snapshot"],
    NATIVE_QUERY_FAILED: ["原生只读查询失败", "native read-only query failed"],
    EXTERNAL_ACCOUNT_WITNESS_REQUIRED: ["外部整户见证", "external whole-account witness"],
  };
  const listed = evidence.map((name) => names[name]?.[zh ? 0 : 1] ?? name);
  return (zh ? "缺少：" : "Missing: ") + listed.join(zh ? "、" : ", ");
}
