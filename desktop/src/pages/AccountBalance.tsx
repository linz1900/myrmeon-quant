import { useEffect, useReducer } from "react";
import type { AccountCash, PersonalAccountStatus } from "../api";
import type { Language } from "../i18n";

// A stopped refresh timer must not keep old service evidence on screen.
export function useBalanceCurrent(expires?: number | null) {
  const [, check] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (!expires || !Number.isSafeInteger(expires)) return;
    const remaining = expires - Date.now();
    if (remaining <= 0) { check(); return; }
    const timer = window.setTimeout(check, remaining);
    document.addEventListener("visibilitychange", check);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", check);
    };
  }, [expires]);
  return typeof expires === "number" && Number.isSafeInteger(expires) && Date.now() < expires;
}

export function AccountBalance({ language, asset, available, details }: {
  language: Language; asset?: string | null; available?: string | null; details?: AccountCash;
}) {
  const zh = language === "zh";
  const known = asset && typeof available === "string" && /^\d+(\.\d+)?$/.test(available);
  return <>
    <strong>{zh ? "账户可用余额" : "Available balance"} {known ? available + " " + asset : zh ? "— 待核对" : "— Unverified"}</strong>
    {known && details && details.asset === asset && details.available === available && <details>
      <summary>{zh ? "余额明细" : "Balance details"}</summary>
      {details.venue_free != null && <div>{zh ? "交易所可用" : "Exchange available"} {details.venue_free} {asset}</div>}
      <div>{zh ? "本机订单预占" : "Local order reserves"} {details.reserved} {asset}</div>
      {(details.external_hold != null || details.external_fee_bound != null) && <>
        <div>{zh ? "外部挂单本金" : "External order principal"} {details.external_hold == null ? "—" : details.external_hold + " " + asset}</div>
        <div>{zh ? "外部挂单手续费上限" : "External order fee cap"} {details.external_fee_bound == null ? "—" : details.external_fee_bound + " " + asset}</div>
        <div>{zh ? "可用余额已考虑外部挂单预占。手续费上限是预留金额，实际费用以成交为准。"
          : "The available balance already accounts for external orders. The fee cap is a reserve. Actual fees depend on fills."}</div>
      </>}
      {details.desk_free != null && details.shared_free != null && (zh
        ? <>手动账户闲钱 {details.desk_free} ＋ 策略可共享闲钱 {details.shared_free} ＝ </>
        : <>Desk free {details.desk_free} + Shared from strategies {details.shared_free} = </>)}
      {zh ? "账本可用" : "Ledger free"} {details.ledger_free} {asset}
      <div>{zh ? "账本可用已扣除本机订单预占，不含专用资金。手动下单和普通策略共用账户可用余额，每笔订单仍受授权和风控限制。"
        : "Ledger free excludes local order reserves and dedicated funds. Manual orders and standard strategies share the available balance. Grants and risk limits still apply."}</div>
    </details>}
  </>;
}

export function ServiceBalance({ account, language, details }: {
  account?: PersonalAccountStatus; language: Language; details?: boolean;
}) {
  const read = account?.local_read;
  const current = useBalanceCurrent(read?.expires_at_ms);
  const cash = current && read?.trusted === true && Number.isSafeInteger(read.finished) && read.finished >= 0 &&
    read.matched === read.finished &&
    account?.credential_revision != null && account.service_status !== "control_unavailable"
    ? read.cash : null;
  return <AccountBalance language={language} asset={cash?.asset} available={cash?.available}
    details={details && cash || undefined}/>;
}
