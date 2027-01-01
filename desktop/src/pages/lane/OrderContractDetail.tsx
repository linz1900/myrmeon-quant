import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { operatorContract, submittedContracts } from "../../api";
import type { Language } from "../../i18n";
import { orderReceipt, orderStatusMatches, type OrderContract } from "./accountOrders";
import { label, liabilityText, OrderRefusal } from "./OrderActivity";
import { ContractLedger } from "./ContractLedger";
import type { LedgerCursor } from "./contractPage";

async function readOriginal(target: OrderContract) {
  const receipt = orderReceipt(target, await submittedContracts());
  if (!receipt) return null;
  const status = await operatorContract({ id: receipt.id, operation: "STATUS", order: target.order });
  if (!orderStatusMatches(target, receipt.id, status)) return null;
  const selected = status.orders?.find(o => o.id === target.order);
  if (!selected) return null;
  return {
    id: receipt.id,
    state: selected.state,
    failure: selected.failure,
    liability: selected.liability,
    serviceOrder: status.journal_blocked === false ? {
      order: selected, product: status.product, durable_prefix: status.durable_prefix, economic_sequence: status.economic_sequence,
    } : undefined,
    historical: status.order_scope === "SELECTED_ORDER",
    expires: status.expires_at,
  };
}

// Never open management controls on a strategy selected by an earlier order.
export function OrderContractDetail({ language, target, scopeKey, accountLabel, onBack, onAll, backToContracts }: {
  backToContracts?: boolean;
  language: Language; target: OrderContract; scopeKey: string; accountLabel?: string;
  onBack: () => void; onAll: () => void;
}) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const [{ revision, initial }, refresh] = useState<{ revision: number; initial?: LedgerCursor }>({ revision: 0 });
  const query = useQuery({
    queryKey: ["order-contract", scopeKey, target, revision],
    queryFn: () => readOriginal(target),
    retry: false, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const verified = !query.isError && !query.isFetching && query.data;
  return <section className="panel order-contract-detail">
    <div className="toolbar">
      <button className="ghost" onClick={onBack}>{backToContracts ? t("← 我的合同", "← My contracts") : t("← 我的订单", "← My orders")}</button>
      {!backToContracts && <button className="ghost" onClick={onAll}>{t("全部合同", "All contracts")}</button>}
    </div>
    <p className="muted">{verified && verified.historical ? t("历史合同 · 只读", "Historical contract · Read only")
      : t("原合同 · 只读", "Original contract · Read only")}</p>
    <h2>{target.strategy}</h2>
    <p>{accountLabel || target.account} · {target.instrument} · {t("合同版本", "Contract version")} {target.generation}</p>
    {query.isPending || query.isFetching ? <p role="status">{t("正在核对回执…", "Checking receipt…")}</p> :
      verified ? <p>
        {t("所选订单", "Selected order")} · {label(verified.state, language)}
        {(verified.state === "PROVEN_NOT_SENT" || verified.state === "REJECTED") &&
          <> · <OrderRefusal order={verified} language={language}/></>}
        {verified.liability != null && verified.liability !== "NONE" &&
          <> · {liabilityText(verified.liability, language === "zh", true)}</>}
        {verified.expires && <> · {t("合同到期", "Contract expiry")} <time dateTime={verified.expires}>
          {verified.expires.replace("T", " ").replace(/Z$/, " UTC")}</time></>}
      </p> : <p role="alert">{t("未能核实原合同状态。仅显示下单时的归属。",
        "Contract status unavailable. Showing ownership recorded at order entry.")}</p>}
    <details>
      <summary>{t("合同与订单编号", "Contract and order IDs")}</summary>
      <p className="muted small">{t("划拨和余额按分账记录。现货持仓仅统计可追溯到本合同原始成交的剩余数量。",
        "Transfers and balances are tracked by book. Spot holdings include only remaining lots linked to this contract’s original fills.")}</p>
      <dl>
        <div><dt>{t("合同", "Contract")}</dt><dd>{target.contract}</dd></div>
        <div><dt>{t("订单", "Order")}</dt><dd>{target.order}</dd></div>
        <div><dt>{t("分账", "Allocation")}</dt><dd>{target.allocation}</dd></div>
        <div><dt>{t("授权", "Grant")}</dt><dd>{target.grant} · {target.grantGeneration}</dd></div>
        <div><dt>{t("通道", "Lane")}</dt><dd>{target.lane}</dd></div>
      </dl>
    </details>
    {verified && <ContractLedger key={verified.id + revision} id={verified.id} target={target} language={language}
      scopeKey={scopeKey} serviceOrder={verified.serviceOrder} initial={initial}
      onRefresh={next => refresh(current => ({ revision: current.revision + 1, initial: next }))} />}
  </section>;
}
