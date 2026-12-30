import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { operatorHistory, type ContractEconomics } from "../../api";
import type { Language } from "../../i18n";
import type { OrderContract } from "./accountOrders";
import { AdvancedJournal, contractPage, type LedgerCursor, type LedgerSection } from "./contractPage";
import { contractFillFees, coversService, selectedSettlement, type SettlementSource, unresolvedOrders } from "./contractEconomics";
import { Decision, label, Orders, time } from "./OrderActivity";

type Row = Record<string, unknown>;
const value = (v: unknown) => typeof v === "string" || typeof v === "number" ? String(v) : "—";

function actionText(action: Row, language: Language) {
  const zh = language === "zh";
  if (action.kind === "NO_ORDER") return label(action.kind, language);
  const symbol = value(action.instrument);
  if (action.kind === "CANCEL") return (zh ? "撤单" : "Cancel") + " · " + symbol;
  const side = label(action.kind === "BUY_FAK_BUDGET" ? "BUY" : action.side, language);
  const size = action.total_pusd != null ? (zh ? "预算 " : "Budget ") + value(action.total_pusd) + " pUSD" : value(action.qty);
  const reduce = action.reduce_only === true ? (zh ? " · 只减仓" : " · Reduce only") : "";
  return symbol + " · " + side + " " + size + " @ " + value(action.price) + reduce;
}

function FillFees({ snapshot, target, id, scopeKey, language }: {
  snapshot: ReturnType<typeof contractPage>; target: OrderContract; id: string; scopeKey: string; language: Language;
}) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const { page, anchor } = snapshot;
  const fees = useQuery({
    queryKey: ["contract-fill-fees", scopeKey, target, id, anchor, snapshot.executionCounts, page.total],
    queryFn: ({ signal }) => contractFillFees(snapshot, target, id, offset => operatorHistory(id, "fills", offset), signal),
    enabled: page.offset === 0 && page.next_offset === null,
    retry: false, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  if (fees.isFetching) return <p role="status">{t("正在核对成交手续费…", "Checking fill fees…")}</p>;
  if (fees.isError) return <p role="alert">{t("无法核实全部成交手续费，请刷新记录。", "Could not verify all fill fees. Refresh history.")}</p>;
  if (!fees.data) return <button className="ghost" onClick={() => void fees.refetch()}>
    {t("汇总全部成交手续费", "Calculate fees across all fills")}
  </button>;
  return <p className="contract-fees"><span className="muted">{t("成交手续费合计", "Total fill fees")}</span>
    {fees.data.map(({asset, amount}) => <strong key={asset}>{amount} {asset}</strong>)}
  </p>;
}

function OriginalLots({ rows, language }: {
  rows: NonNullable<ContractEconomics["origin_inventory"]>; language: Language;
}) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const visible = rows.filter(row => [row.held, row.elsewhere, row.transferred_out, row.returned].some(n => n !== "0"));
  if (!visible.length) return null;
  return <details className="original-lots" open={visible.some(row => row.transferred_out !== "0" || row.returned !== "0")}>
    <summary>{t("原始买入持仓与转仓明细", "Original purchases and transfers")}</summary>
    <p className="muted small">{t("按原始成交追踪。买入手续费为已付份额，转仓数量为累计值。",
      "Tracked by original fill. Entry fees were already paid. Transfers are cumulative.")}</p>
    {visible.map(row => <div key={JSON.stringify([row.asset, row.quote])}>
      {(["held", "elsewhere"] as const).map(key => row[key] !== "0" && <p className="lot-balances" key={key}>
        <span>{key === "held" ? t("原账本留存", "Held in original book") : t("其他账本留存", "Held in other books")}
          {" "}<strong>{row[key]} {row.asset}</strong></span>
        <span>{t("留存成本", "Remaining cost")} {row[`${key}_cost`]} {row.quote}</span>
        <span>{t("已付买入手续费", "Paid entry fee")} {row[`${key}_entry_fee`]} {row.quote}</span>
      </p>)}
      {(row.transferred_out !== "0" || row.returned !== "0") && <p className="lot-balances">
        <span>{row.asset} / {row.quote}</span>
        <span>{t("原账本累计转出", "Transferred out of original book")} <strong>{row.transferred_out} {row.asset}</strong></span>
        <span>{t("累计转回", "Returned to original book")} <strong>{row.returned} {row.asset}</strong></span>
      </p>}
    </div>)}
  </details>;
}

function SettlementDetails({ data, language }: { data: ContractEconomics; language: Language }) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const amounts = (title: string, rows: ContractEconomics["net_movements"], className = "contract-fees") =>
    <p className={className}><span className="muted">{title}</span>
      {rows.length ? rows.map(({ asset, amount }) => <strong key={asset}>{amount} {asset}</strong>) :
        <strong>{t("无", "None")}</strong>}
    </p>;
  const { funding, redemption } = data;
  const excluded = funding?.excluded_book ?? redemption?.excluded_book ?? 0;
  return <>
    {data.perpetual ? <>
      <p className="contract-fees"><span className="muted">{t("成交已实现盈亏（扣费前）", "Realized P&L before fees")}</span>
        <strong>{data.perpetual.realized_pnl} {data.perpetual.quote}</strong></p>
      {amounts(t("扣费后已实现盈亏", "Realized P&L after fees"), data.net_movements.length ? data.net_movements :
        [{asset: data.perpetual.quote, amount: "0"}])}
      <p className="contract-fees"><span className="muted">{t("追加保证金", "Margin added")}</span>
        <strong>{data.perpetual.margin_added} {data.perpetual.quote}</strong></p>
      <p className="contract-fees"><span className="muted">{t("释放保证金", "Margin released")}</span>
        <strong>{data.perpetual.margin_released} {data.perpetual.quote}</strong></p>
      <p className="muted small">{t("仅统计原合同成交。保证金变动不计入盈亏，未计资金费和共享仓位浮盈亏。",
        "Only this contract’s fills are included. P&L excludes margin movements, funding and unrealized changes in the shared position.")}</p>
      {funding && funding.allocated > 0 && <>
        {amounts(t("本合同已收资金费", "Funding received by this contract"),
          [{asset: data.perpetual.quote, amount: funding.received}])}
        {amounts(t("本合同已付资金费", "Funding paid by this contract"),
          [{asset: data.perpetual.quote, amount: funding.paid}])}
      </>}
      {funding && funding.unassigned_account > 0 && <p className="muted small">
        {t("账户未分配资金费笔数", "Unassigned account funding entries")} · {funding.unassigned_account}
      </p>}
    </> : <>
      {amounts(t("成交净变动（含手续费）", "Net fill movements including fees"), data.net_movements)}
      {amounts(t("本账本中原成交剩余持仓", "Original lots remaining in this book"), data.remaining_lots)}
      {data.product === "PREDICTION_CLAIM" && <p className="muted small">{t(
        "剩余份额按账本记录。成交净变动不含赎回款、赎回费或预计赔付。",
        "Remaining shares follow the ledger. Fill movements exclude redemption proceeds, redemption fees and expected payouts.")}</p>}
      {redemption && redemption.allocated > 0 && <>
        {amounts(t("本合同已赎回份额", "Shares redeemed for this contract"), redemption.burned)}
        {amounts(t("赎回到账（扣费前）", "Redemption proceeds before fees"), redemption.received)}
        {amounts(t("赎回费用", "Redemption fees"), redemption.fees)}
      </>}
    </>}
    {excluded > 0 && <p className="muted small">
      {funding ? t("同账本未计入本合同的资金费笔数", "Book funding entries excluded from this contract") :
        t("同账本未计入本合同的赎回笔数", "Book redemption entries excluded from this contract")} · {excluded}
    </p>}
    {amounts(t("成交手续费合计", "Total fill fees"), data.fill_fees)}
    {data.recorded_charges && <>
      {amounts(redemption?.fees.length ? t("本合同已入账订单费用", "Order charges recorded for this contract") :
        t("本合同已入账费用合计", "Total charges recorded for this contract"), data.recorded_charges, "contract-charges")}
      <p className="muted small">{t("已含成交手续费和单独入账的买入费，不含无法归属的账户费用。",
        "Includes fill fees and separately posted entry fees. Excludes unattributed account fees.")}</p>
    </>}
    {amounts(t("订单预留", "Order reserves"), data.order_reserves)}
    {redemption && redemption.book_reserved.length > 0 && <div role="status">
      {amounts(t("策略账本待赎回预留份额", "Shares reserved for redemption across the strategy book"),
        redemption.book_reserved, "book-settlement")}
      <p>{t("预留份额尚未核销，归属以实际赎回时消耗的持仓为准。",
        "These shares are still held. The lots consumed at settlement determine the contract.")}</p>
    </div>}
    {data.origin_inventory && <OriginalLots rows={data.origin_inventory} language={language}/>}
    {data.book_settlement_due && <div role="status">
      {data.book_settlement_amounts && amounts(t("策略账本待结算总额", "Unsettled amounts across the strategy book"),
        data.book_settlement_amounts, "book-settlement")}
      <p>{t("共享账本有待结算款项，无法单独归到本合同。",
        "The shared book has an unsettled balance. Its contract attribution is unknown.")}</p>
    </div>}
  </>;
}

function LedgerRows({ rows, section, selected, language }: {
  rows: Row[]; section: LedgerSection; selected: string; language: Language;
}) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  if (!rows.length) return <p className="muted">{section === "decisions"
    ? t("未记录已接受或已拒绝的决策。", "No accepted or rejected decisions recorded.")
    : t("暂无成交。", "No fills recorded.")}</p>;
  // An order history without a command receipt or account cannot expose cancellation.
  if (section === "orders") return <Orders rows={rows} language={language} selectedOrder={selected}/>;
  const fills = section === "fills";
  return <div className="ledger-table"><table>
    <thead><tr>
      <th>{t("时间", "Time")} · UTC</th>
      {fills ? <><th>{t("标的", "Instrument")}</th><th>{t("价格", "Price")}</th><th>{t("数量", "Quantity")}</th>
        <th>{t("手续费", "Fee")}</th></> : <><th>{t("提案", "Proposal")}</th><th>{t("结果", "Outcome")}</th>
        <th>{t("订单数", "Orders")}</th></>}
      <th>{t("明细", "Details")}</th>
    </tr></thead>
    <tbody>{rows.map(row => <tr key={value(fills ? row.fill_digest : row.event_id)}>
      {fills ? <>
        <td><time>{time(row.trade_occurrence_ns ?? row.order_transaction_ns ?? row.at_ns)}</time>
          <small>{row.trade_occurrence_ns != null ? t("成交时间", "Trade time") :
            row.order_transaction_ns != null ? t("订单处理时间", "Order transaction") : t("记录时间", "Recorded time")}</small></td>
        <td>{value(row.instrument)}{row.order_id === selected && <small className="ledger-selected">{t("所选订单", "Selected order")}</small>}</td>
        <td>{value(row.price)}</td><td>{value(row.qty)}</td><td>{value(row.fee)} {value(row.fee_asset)}</td>
      </> : <>
        <td><time>{time(row.logical_ns)}</time></td>
        <td>{(row.actions as Row[]).map((a, i) => <div key={i}>{actionText(a, language)}</div>)}</td>
        <td><Decision row={row} language={language}/></td><td>{value(row.orders)}</td>
      </>}
      <td><details><summary>{t("编号", "IDs")}</summary>
        {fills ? <>
          <small>{t("交易所成交编号", "Venue trade ID")}</small>{value(row.native_trade_id)}
          <small>{t("订单", "Order")}</small>{value(row.order_id)}
        </> : <>
          <small>{t("决策", "Decision")}</small>{value(row.decision)}
          <small>{t("事件", "Event")}</small>{value(row.event_id)}
        </>}
      </details></td>
    </tr>)}</tbody>
  </table></div>;
}

export function ContractLedger({ id, target, scopeKey, language, serviceOrder, initial, onRefresh }: {
  serviceOrder: SettlementSource | undefined;
  id: string; target: OrderContract; scopeKey: string; language: Language; initial?: LedgerCursor; onRefresh: (cursor?: LedgerCursor) => void;
}) {
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const [cursor, setCursor] = useState<LedgerCursor>(initial ?? { section: "orders", offset: 0 });
  const { section, offset, anchor, priorKeys = [] } = cursor;
  const query = useQuery({
    queryKey: ["original-contract-history", scopeKey, target, id, section, offset, anchor, cursor.executionCounts, cursor.economics, cursor.refreshFrom],
    queryFn: async () => {
      const snapshot = contractPage(await operatorHistory(id, section, offset), target, id, cursor);
      if (cursor.refreshFrom && !coversService(snapshot, serviceOrder)) throw Error("STALE_CONTRACT_HISTORY");
      return snapshot;
    },
    retry: false, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const result = !query.isError && !query.isFetching ? query.data : undefined;
  const page = result?.page;
  const settlement = result && selectedSettlement(result, serviceOrder);
  const advanced = query.error instanceof AdvancedJournal ? query.error.anchor : undefined;
  const tabs: [LedgerSection, string][] = [
    ["orders", t("订单", "Orders")], ["fills", t("成交", "Fills")], ["decisions", t("决策", "Decisions")],
  ];
  return <section className="contract-ledger" aria-label={t("合同记录", "Contract history")}>
    <div className="toolbar">
      {tabs.map(([key, title]) => <button key={key} className="ghost" aria-pressed={key === section}
        disabled={query.isFetching} onClick={() => key !== section && setCursor({
          section: key, offset: 0, anchor: result?.anchor ?? anchor ?? cursor.refreshFrom,
          executionCounts: result?.executionCounts ?? cursor.executionCounts,
          economics: result?.economics ?? cursor.economics,
        })}>{title}</button>)}
      <button className="ghost" disabled={query.isFetching} onClick={() => onRefresh(advanced
        ? { section, offset: 0, refreshFrom: advanced } : undefined)}>{t("刷新记录", "Refresh history")}</button>
    </div>
    {query.isFetching ? <p role="status">{t("正在核对记录…", "Checking history…")}</p> :
      advanced ? <p role="alert">{t("日志已更新。请刷新记录，重新核对此页。",
        "The journal has advanced. Refresh history to verify this section again.")}</p> :
      !result || !page ? <p role="alert">{t("无法核实此页的原合同或日志版本。请刷新记录。",
        "Could not verify the original contract or journal version. Refresh history.")}</p> :
        <div key={section + offset}>
          <p className="muted small">{section === "decisions" ? t("仅含已接受和已拒绝的决策", "Accepted and rejected decisions only") :
            t("本合同共 ", "Contract total · ") + page.total + (section === "orders"
              ? t(" 笔订单", page.total === 1 ? " order" : " orders")
              : t(" 笔成交", page.total === 1 ? " fill" : " fills"))}
            {" · "}{t("第 ", "Page ")}{Math.floor(offset / 25) + 1}{language === "zh" ? " 页" : ""}</p>
          {section === "orders" && <p>{t("未结订单", "Orders with unresolved obligations")} · <strong>
            {unresolvedOrders(result) ?? t("待核对", "Unverified")}</strong></p>}
          {section === "orders" && page.contract_economics && page.data.some(row => row.id === target.order) &&
            (settlement ? <SettlementDetails data={settlement} language={language}/> :
              <p role="alert">{t("服务状态与结算记录尚未核对，请刷新记录。",
                "Could not confirm the settlement against the current order. Refresh history.")}</p>)}
          {section === "fills" && page.data.length > 0 && <FillFees snapshot={result} target={target}
            id={id} scopeKey={scopeKey} language={language}/>}
          <LedgerRows language={language} rows={page.data} section={section} selected={target.order}/>
          {(offset > 0 || page.next_offset !== null) && <div className="toolbar">
            <button className="ghost" disabled={!offset} onClick={() => setCursor({section, offset: offset - 25,
              anchor: result.anchor, executionCounts: result.executionCounts, total: page.total,
              economics: result.economics, priorKeys: priorKeys.slice(0, -25)})}>{t("上一页", "Previous")}</button>
            <button className="ghost" disabled={page.next_offset === null}
              onClick={() => page.next_offset !== null && setCursor({section, offset: page.next_offset,
                anchor: result.anchor, executionCounts: result.executionCounts, total: page.total,
                economics: result.economics, priorKeys: [...priorKeys, ...result.keys]})}>{t("下一页", "Next")}</button>
          </div>}
        </div>}
  </section>;
}
