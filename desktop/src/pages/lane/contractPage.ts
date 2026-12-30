import type { OperatorHistoryPage, ContractEconomics, OperatorReceipt } from "../../api";
import { atoms, decimal } from "./fundingReturns";
import { matchesOrderBinding, orderReceipt, type OrderContract } from "./accountOrders";

// Fixed USD-M books use the original strategy receipt. They do not have a manual-order index.
export function perpetualHistoryTargets(page: OperatorHistoryPage, receipt: OperatorReceipt) {
  const { account, allocation_id: allocation, order_binding: binding } = receipt;
  if (!account || !allocation || !binding || receipt.id !== page.id || !page.data.length ||
      receipt.contract_id !== binding.contract_id || page.contract_economics?.product !== "PERP" ||
      !text(binding.grant_id) || !text(binding.lane_id) || !text(binding.contract_id) ||
      !count(binding.generation) || !binding.generation || !count(binding.grant_generation) || !binding.grant_generation)
    return;
  const targets = new Map<string, OrderContract>();
  for (const row of page.data) {
    if (!digest(row.id) || !text(row.instrument) || row.product !== "PERP" || row.strategy !== receipt.strategy)
      return;
    const target = { account, allocation, strategy: receipt.strategy, order: row.id, instrument: row.instrument,
      lane: binding.lane_id, contract: binding.contract_id, generation: binding.generation,
      grant: binding.grant_id, grantGeneration: binding.grant_generation };
    if (!orderReceipt(target, [receipt])) return;
    if (!targets.size) {
      try { contractPage(page, target, receipt.id, { section: "orders", offset: page.offset }); }
      catch { return; }
    }
    targets.set(row.id, target);
  }
  return targets;
}

export type LedgerSection = "orders" | "fills" | "decisions";
export type LedgerCursor = {
  section: LedgerSection;
  offset: number;
  anchor?: string;
  refreshFrom?: string;
  executionCounts?: string;
  economics?: string;
  total?: number | null;
  priorKeys?: string[];
};

// A moving first page may be reopened only after the user requests a new
// snapshot. Do not carry rows, totals or settlement between revisions.
export class AdvancedJournal extends Error {
  constructor(readonly anchor: string) { super("CONTRACT_HISTORY_CHANGED"); }
}

function advances(previous: string, next: string) {
  const [stream, prefix, , revision, version] = JSON.parse(previous);
  const [s, p, , r, v] = JSON.parse(next);
  return stream === s && version === v && p > prefix && r >= revision;
}

const text = (v: unknown): v is string => typeof v === "string" && v.trim().length > 0;
const digest = (v: unknown): v is string => typeof v === "string" && /^[a-f0-9]{64}$/.test(v);
const count = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v) && v >= 0;

const assetCode = (v: unknown): v is string => typeof v === "string" && /^[a-zA-Z0-9._:/-]{1,128}$/.test(v);

function amount(value: unknown, minimum = 0n) {
  const n = atoms(value);
  if (n === null || n < minimum || n >= (1n << 127n) || decimal(n) !== value)
    throw Error("INVALID_ASSET_TOTALS");
  return n;
}

function verifyInventory({ origin_inventory: rows, remaining_lots }: ContractEconomics) {
  if (rows === undefined) return;
  if (!Array.isArray(rows)) throw Error("INVALID_ORIGIN_INVENTORY");
  const pairs = new Set<string>();
  const remaining = new Map(remaining_lots.map(row => [row.asset, amount(row.amount)]));
  for (const row of rows) {
    if (!assetCode(row?.asset) || !assetCode(row.quote)) throw Error("INVALID_ORIGIN_INVENTORY");
    const pair = JSON.stringify([row.asset, row.quote]);
    if (pairs.has(pair)) throw Error("DUPLICATE_ORIGIN_INVENTORY");
    pairs.add(pair);
    for (const key of ["held", "elsewhere"] as const) {
      const quantity = amount(row[key]);
      const cost = amount(row[`${key}_cost`]);
      const fee = amount(row[`${key}_entry_fee`]);
      if (!quantity && (cost || fee)) throw Error("INCONSISTENT_ORIGIN_COST");
      if (key === "held") remaining.set(row.asset, (remaining.get(row.asset) ?? 0n) - quantity);
    }
    amount(row.transferred_out);
    amount(row.returned);
  }
  for (const n of remaining.values()) if (n !== 0n) throw Error("INCONSISTENT_ORIGIN_HOLDINGS");
}

function verifyAmounts(rows: ContractEconomics["net_movements"] | undefined, signed = false) {
  if (!Array.isArray(rows)) throw Error("INVALID_ASSET_TOTALS");
  const seen = new Set<string>();
  for (const row of rows) {
    amount(row?.amount, signed ? -(1n << 127n) : 1n);
    if (!assetCode(row.asset) || seen.has(row.asset)) throw Error("INVALID_ASSET_TOTALS");
    seen.add(row.asset);
  }
}

function verifyPostings({ product, funding, redemption }: ContractEconomics) {
  if (funding !== undefined) {
    if (product !== "PERP" || !count(funding?.allocated) || !count(funding.excluded_book) ||
        !count(funding.unassigned_account)) throw Error("INVALID_CONTRACT_FUNDING");
    const received = amount(funding.received), paid = amount(funding.paid);
    if (!funding.allocated && (received || paid)) throw Error("INVALID_CONTRACT_FUNDING");
  }
  if (redemption !== undefined) {
    if (product !== "PREDICTION_CLAIM" || !count(redemption?.allocated) || !count(redemption.excluded_book))
      throw Error("INVALID_CONTRACT_REDEMPTION");
    for (const rows of [redemption.burned, redemption.received, redemption.fees, redemption.book_reserved])
      verifyAmounts(rows);
    if (redemption.burned.length > redemption.allocated ||
        (redemption.allocated > 0) !== (redemption.burned.length > 0) ||
        (!redemption.allocated && (redemption.received.length || redemption.fees.length)))
      throw Error("INVALID_CONTRACT_REDEMPTION");
  }
}

function verifyEconomics(summary: ContractEconomics, target: OrderContract) {
  const binding = summary?.binding;
  if (!binding || binding.strategy_id !== target.strategy || binding.allocation_id !== target.allocation ||
      binding.contract_id !== target.contract || binding.generation !== target.generation ||
      binding.grant_id !== target.grant || binding.grant_generation !== target.grantGeneration ||
      binding.execution_id !== null || typeof summary.book_settlement_due !== "boolean")
    throw Error("UNVERIFIED_CONTRACT_SETTLEMENT");
  for (const key of ["net_movements", "remaining_lots", "fill_fees", "order_reserves",
    "recorded_charges", "book_settlement_amounts"] as const) {
    const rows = summary[key];
    if ((key === "recorded_charges" || key === "book_settlement_amounts") && rows === undefined) continue;
    verifyAmounts(rows, key === "net_movements");
  }
  if (summary.book_settlement_amounts !== undefined &&
      (summary.book_settlement_amounts.length > 0) !== summary.book_settlement_due)
    throw Error("INCONSISTENT_BOOK_SETTLEMENT");
  if (summary.recorded_charges) {
    const charges = new Map(summary.recorded_charges.map(row => [row.asset, amount(row.amount)]));
    for (const fee of summary.fill_fees) {
      if ((charges.get(fee.asset) ?? 0n) < amount(fee.amount)) throw Error("INCONSISTENT_RECORDED_CHARGES");
    }
  }
  if (summary.product === "PERP") {
    const p = summary.perpetual;
    if (!p || !assetCode(p.quote) || summary.remaining_lots.length || summary.origin_inventory !== undefined ||
        summary.recorded_charges !== undefined ||
        [...summary.net_movements, ...summary.fill_fees, ...summary.order_reserves].some(r => r.asset !== p.quote))
      throw Error("INVALID_MARGIN_SETTLEMENT");
    amount(p.margin_added);
    amount(p.margin_released);
    const pnl = amount(p.realized_pnl, -(1n << 127n));
    const fees = amount(summary.fill_fees[0]?.amount ?? "0");
    if (amount(summary.net_movements[0]?.amount ?? "0", -(1n << 127n)) !== pnl - fees)
      throw Error("INCONSISTENT_MARGIN_SETTLEMENT");
  } else if (summary.perpetual !== undefined ||
      (summary.product !== undefined && summary.product !== "SPOT" && summary.product !== "PREDICTION_CLAIM")) {
    throw Error("INVALID_SETTLEMENT_PRODUCT");
  }
  verifyInventory(summary);
  verifyPostings(summary);
}

// Decisions prove accepted and rejected events. Their coverage and totals are
// deliberately different from the order and fill projection of the same journal.
export function contractPage(page: OperatorHistoryPage, target: OrderContract, id: string, cursor: LedgerCursor) {
  const { section, offset } = cursor;
  const { data, next_offset: next, total } = page;
  const decisions = section === "decisions";
  const coverage = decisions
    ? page.coverage === "LANE_JOURNAL_ACCEPTED_REJECTED" && page.order_scope == null && total === null
    : page.coverage === "LANE_JOURNAL_STREAM" && page.order_scope === "LIVE_CONTRACT" &&
      count(total) && page.execution_metrics?.[section] === total && count(page.execution_metrics?.orders) &&
      page.execution_metrics.orders > 0;
  if (!coverage || page.id !== id || page.account !== target.account || page.strategy_id !== target.strategy ||
      page.allocation_id !== target.allocation || page.contract_id !== target.contract ||
      !matchesOrderBinding(target, page.order_binding) || page.section !== section || page.offset !== offset ||
      page.source !== "journal" || !text(page.journal_stream) || !text(page.strategy_version) ||
      !count(page.durable_prefix) || page.durable_prefix === 0 || !digest(page.durable_digest) ||
      !count(page.financial_revision) || !Array.isArray(data) || data.length > 25 ||
      (offset !== 0 && !data.length) ||
      (next !== null && (data.length !== 25 || next !== offset + data.length)) ||
      (total !== null && (offset + data.length > total || (next !== null) !== (offset + data.length < total))) ||
      (cursor.total !== undefined && cursor.total !== total)) throw Error("UNVERIFIED_CONTRACT_PAGE");

  const anchor = JSON.stringify([page.journal_stream, page.durable_prefix, page.durable_digest,
    page.financial_revision, page.strategy_version]);
  if (cursor.refreshFrom !== undefined && (offset !== 0 ||
      (cursor.refreshFrom !== anchor && !advances(cursor.refreshFrom, anchor))))
    throw Error("CONTRACT_HISTORY_CHANGED");
  if (cursor.anchor !== undefined && cursor.anchor !== anchor) {
    if (offset === 0 && section !== "orders" && advances(cursor.anchor, anchor))
      throw new AdvancedJournal(anchor);
    throw Error("CONTRACT_HISTORY_CHANGED");
  }
  const executionCounts = decisions ? cursor.executionCounts : JSON.stringify([
    page.execution_metrics?.orders, page.execution_metrics?.fills, page.execution_metrics?.unresolved_orders,
  ]);
  if (cursor.executionCounts !== undefined && executionCounts !== cursor.executionCounts)
    throw Error("CONTRACT_EXECUTION_COUNTS_CHANGED");
  let economics = cursor.economics;
  if (page.contract_economics !== undefined) {
    if (section !== "orders") throw Error("UNEXPECTED_CONTRACT_SETTLEMENT");
    verifyEconomics(page.contract_economics, target);
  }
  if (section === "orders") {
    economics = JSON.stringify(page.contract_economics ?? null);
    if (cursor.economics !== undefined && cursor.economics !== economics)
      throw Error("CONTRACT_SETTLEMENT_CHANGED");
  }
  const previous = new Set(cursor.priorKeys);
  const keys = data.map(row => {
    const key = decisions ? row.event_id : section === "fills" ? row.fill_digest : row.id;
    if (!digest(key) || previous.has(key) || (row.contract_id != null && row.contract_id !== target.contract) ||
        (row.account != null && row.account !== target.account) ||
        (section === "orders" && (row.strategy !== target.strategy || !text(row.instrument))) ||
        (section === "fills" && (!digest(row.order_id) || !text(row.instrument) ||
          (page.execution_metrics?.orders === 1 && row.order_id !== target.order))) ||
        ((row.id === target.order || row.order_id === target.order) && row.instrument !== target.instrument) ||
        (decisions && (!count(row.ordinal) || !Array.isArray(row.actions) ||
          row.actions.some(a => !a || !text(a.kind))))) throw Error("UNVERIFIED_CONTRACT_ROW");
    previous.add(key);
    return key;
  });
  if (section === "orders" && next === null && !previous.has(target.order)) throw Error("ORIGINAL_ORDER_MISSING");
  return { page, anchor, keys, executionCounts, economics };
}
