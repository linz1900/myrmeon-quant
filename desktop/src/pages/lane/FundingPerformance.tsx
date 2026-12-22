import { useEffect, useState } from "react";
import type { FundingBook, FundingView } from "../../fundingApi";
import { atoms, decimal, percent, profitTarget } from "./fundingReturns";

type Target = { basis: string; rate: string; start: bigint; amount: bigint; reached: boolean };

export function FundingPerformance({ book, view, zh }: {book: FundingBook; view: FundingView; zh: boolean}) {
  const [rate, setRate] = useState("");
  const [target, setTarget] = useState<Target | null>(null);
  const amount = profitTarget(book.principal, rate);
  const settled = view.stage === "READY" ? atoms(book.profit) : null;
  const delta = target && settled != null ? settled - target.start : null;
  const reached = target && delta != null && delta >= target.amount;
  useEffect(() => {
    if (reached) setTarget(old => old && !old.reached ? {...old, reached: true} : old);
  }, [reached]);
  const label = zh ? "已实现净收益率 · 相对初始本金" : "Net realized return · initial principal";
  return <div className="fund-performance">
    <p>{label} <strong>{view.stage === "READY" ? percent(book.profit, book.initial_principal) : "—"}</strong></p>
    {book.profit == null && book.quote_realized_net != null && <p className="muted">{zh
      ? "净收益暂不可核实。请检查费用折算、结算和对账状态。盈利提醒暂停计算。"
      : "Net profit is unavailable. Check fee valuation, settlement and reconciliation. Profit alerts are paused."}</p>}
    <details open={target?.reached || undefined}>
      <summary>{zh ? "盈利提醒" : "Profit alert"}</summary>
      <p className="muted">{zh
        ? "从设置时起按已实现净收益计算。仅在本分账页面打开时观察，离开后清除。不会自动下单或划拨。"
        : "Tracks net realized PnL from setup while this book stays open. Leaving clears it. No orders or transfers."}</p>
      <div className="toolbar">
        <label>{zh ? "在用本金的 %" : "% of active principal"} <input value={rate} inputMode="decimal"
          size={7} maxLength={9} onChange={e => setRate(e.target.value)} /></label>
        <span>{amount != null ? decimal(amount) : "—"} {view.asset}</span>
        <button type="button" disabled={amount == null || settled == null} onClick={() => {
          if (amount != null && settled != null && book.principal)
            setTarget({basis:book.principal, rate, amount, start:settled, reached:false});
        }}>{target ? (zh ? "从现在重新计算" : "Restart from now") : (zh ? "设置提醒" : "Set alert")}</button>
        {target && <button type="button" onClick={() => setTarget(null)}>{zh ? "清除" : "Clear"}</button>}
      </div>
      {target && <p role="status">
        {target.reached && <strong>{zh ? "目标已达到 · " : "Target reached · "}</strong>}
        {target.basis} × {target.rate}% = {decimal(target.amount)} {view.asset}
        {" · "}{zh ? "本轮净收益 " : "Net this period "}{delta == null ? "—" : decimal(delta)}
        {target.basis !== book.principal && (zh ? " · 本金已变化，目标金额不变" : " · Principal changed. Target unchanged.")}
      </p>}
    </details>
  </div>;
}
