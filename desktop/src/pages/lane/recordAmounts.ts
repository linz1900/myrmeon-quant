import { atoms, decimal } from "./fundingReturns";

export function money(value: unknown): string {
  // Native amounts are fixed-point strings. Keep every atom in the summary
  // just as in the fill rows, including fees smaller than one cent.
  if (typeof value === "number") {
    return Number.isFinite(value) ? value.toLocaleString(undefined, { maximumFractionDigits: 8 }) : "—";
  }
  const fixed = atoms(value);
  if (fixed == null) return "—";
  const [whole, fraction] = decimal(fixed).split(".");
  return whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",") + (fraction ? "." + fraction : "");
}

// Paid fees include open inventory. Pending fees and realized costs are
// separate projections. No currency conversion is performed in the UI.
function byAsset(rows: unknown): string | null {
  if (!Array.isArray(rows) || !rows.length) return null;
  return rows.map(row => {
    if (!row || typeof row.asset !== "string" || !row.asset) return "—";
    return [money(row.amount), row.asset].join(" ");
  }).join(" · ");
}

const issues: Record<string, [string, string]> = {
  FILL_PENDING_SETTLEMENT: ["成交待结算", "Fills awaiting settlement"],
  MISSING_TERMINAL_FILL_DETAILS: ["已结束订单的成交明细不全", "Final order fill details are incomplete"],
  PAPER_QUOTE_FEE_PENDING: ["模拟交易计价币手续费待结算", "Paper quote fee awaiting settlement"],
  UNVALUED_REALIZED_FEE_ASSET: ["部分手续费无法折算为计价币", "Some fees cannot be valued in the quote asset"],
  HISTORICAL_FUNDING_OWNER_UNKNOWN: ["历史资金费归属未核实", "Historical funding ownership is unknown"],
  PERP_ACCOUNT_RECONCILIATION_PENDING: ["永续合约账户待核对", "Perpetual account reconciliation pending"],
  REVERTED_REDEMPTION_FEE_UNATTRIBUTED: ["赎回撤销费用归属未核实", "Reverted redemption fee ownership is unknown"],
  UNVALUED_REDEMPTION_COLLATERAL: ["赎回抵押品价值未核实", "Redemption collateral value is unknown"],
};

export function recordFees(performance: Record<string, unknown> | null, quote: string, zh: boolean) {
  const legacy = performance?.fees_paid;
  const paid = byAsset(performance?.fees_paid_by_asset) ??
    (legacy == null ? "—" : [money(legacy), quote].join(" ").trim());
  const pending = byAsset(performance?.pending_fees_by_asset);
  const reasons = performance?.unavailable_reasons;
  const details = Array.isArray(reasons) ? reasons.map(reason => {
    if (typeof reason !== "string" || !Object.hasOwn(issues, reason)) return null;
    return issues[reason][zh ? 0 : 1];
  }).filter(Boolean) : [];
  const partial = performance?.realized_pnl_status === "PARTIAL" || details.length > 0;
  const status = partial ? [zh ? "盈亏核算未完成" : "Partial P&L", ...details].join(" · ") : null;
  return {paid, pending, status};
}

// Show only attributed costs from this performance row. Paid fees can also
// cover open inventory. Neither the native breakdown nor paid fees are added
// to the quote amount, and funding is already signed by the ledger.
export function realizedCosts(performance: Record<string, unknown> | null) {
  const quote = performance?.quote_asset;
  const quoted = (value: unknown, signed = false) => {
    const fixed = atoms(value);
    if (fixed == null || typeof quote !== "string" || !quote.trim()) return "—";
    return (signed && fixed > 0n ? "+" : "") + money(value) + " " + quote;
  };
  const fees = quoted(performance?.realized_fees);
  const rows = performance?.realized_fees_by_asset;
  const native = Array.isArray(rows) && (fees === "—" || rows.some(row => row?.asset !== quote))
    ? byAsset(rows) : null;
  const funding = performance?.funding_cashflow;
  const showFunding = performance?.fee_allocation === "WEIGHTED_AVERAGE_OPEN_POSITION" || Boolean(atoms(funding));
  return {fees, native, funding: showFunding ? quoted(funding, true) : null};
}
