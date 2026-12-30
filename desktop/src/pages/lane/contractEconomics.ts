import type { OperatorHistoryPage, OperatorOrder, OperatorStatus } from "../../api";
import type { OrderContract } from "./accountOrders";
import { contractPage } from "./contractPage";
import { atoms, decimal } from "./fundingReturns";

type VerifiedPage = ReturnType<typeof contractPage>;

export type SettlementSource = Pick<OperatorStatus, "durable_prefix" | "economic_sequence" | "product"> & { order: OperatorOrder };

// Another order can consume these lots without changing the selected buy.
// A later history read may advance, but cannot predate either Service cursor.
function covers(prefix: number, sequence: string) {
  return typeof sequence === "string" && /^[1-9]\d*$/.test(sequence) && Number(sequence) <= prefix;
}

export function coversService({ page }: VerifiedPage, source: SettlementSource | undefined) {
  const prefix = page.durable_prefix;
  return !!source && prefix !== undefined && covers(prefix, source.durable_prefix) &&
    (source.economic_sequence === undefined || covers(prefix, source.economic_sequence));
}

export function selectedSettlement(snapshot: VerifiedPage, source: SettlementSource | undefined) {
  const { page } = snapshot;
  if (!source || !coversService(snapshot, source)) return null;
  const service = source.order;
  const row = page.data.find(item => item.id === service.id);
  if (!row || page.section !== "orders" || !page.contract_economics ||
      row.instrument !== service.instrument || row.state !== service.state || row.side !== service.side ||
      row.price !== service.price || row.filled_qty !== service.filled ||
      (service.quantity !== null && row.qty !== service.quantity) || row.liability !== service.liability ||
      row.reserved_cash !== service.reserved_cash || row.reserved_qty !== service.reserved_qty ||
      (row.reserved_fee ?? "0") !== service.reserved_fee ||
      ![service.price, service.filled, service.reserved_cash, service.reserved_qty, service.reserved_fee]
        .every(amount => atoms(amount) !== null) || !service.liability) return null;
  // Historical payloads without a product were produced only for Spot.
  if ((source.product ?? "SPOT") !== (page.contract_economics.product ?? "SPOT")) return null;
  return page.contract_economics;
}

// BOOK_SETTLEMENT_DUE describes the shared strategy book. It is not a
// remaining obligation of the order that happens to carry the warning.
export function unresolvedOrders({ page }: VerifiedPage): number | null {
  const count = page.execution_metrics?.unresolved_orders;
  if (page.section !== "orders" || page.total === null || typeof count !== "number" ||
      !Number.isSafeInteger(count) || count < 0 || count > page.total) return null;
  let knownOpen = 0, knownClear = 0;
  for (const row of page.data) {
    switch (row.liability) {
      case "SETTLEMENT_PENDING": case "PARTIAL_AND_RESERVED": case "RESERVED": case "FEE_PENDING":
        knownOpen++;
        break;
      case "NONE": case "BOOK_SETTLEMENT_DUE":
        knownClear++;
    }
  }
  return count < knownOpen || count > page.total - knownClear ? null : count;
}

// Scan the full contract only on request when paging is necessary. Revalidate
// every response against the visible journal cut before publishing any sum.
export async function contractFillFees(snapshot: VerifiedPage, target: OrderContract, id: string,
  read: (offset: number) => Promise<OperatorHistoryPage>, signal: AbortSignal) {
  const { page, anchor, executionCounts } = snapshot;
  const orderCount = page.execution_metrics?.orders;
  if (page.section !== "fills" || !page.total || !orderCount) throw Error("NO_FILL_EVIDENCE");
  const totals = new Map<string, bigint>();
  const digests = new Set<string>();
  const trades = new Set<string>();
  const orders = new Set<string>();
  let offset = 0;
  for (;;) {
    signal.throwIfAborted();
    const next = offset === page.offset ? page : await read(offset);
    signal.throwIfAborted();
    contractPage(next, target, id, { section: "fills", offset, anchor, executionCounts, total: page.total });
    for (const row of next.data) {
      const { fill_digest, native_trade_id, order_id, fee, fee_asset } = row;
      const amount = atoms(fee);
      const trade = JSON.stringify([order_id, native_trade_id]);
      if (typeof fill_digest !== "string" || digests.has(fill_digest) || typeof order_id !== "string" ||
          typeof native_trade_id !== "string" || !native_trade_id.trim() || trades.has(trade) ||
          typeof fee_asset !== "string" || !/^[a-zA-Z0-9._:/-]{1,128}$/.test(fee_asset) ||
          amount === null || amount < 0n || amount >= (1n << 127n)) throw Error("INVALID_FILL_EVIDENCE");
      digests.add(fill_digest);
      trades.add(trade);
      orders.add(order_id);
      totals.set(fee_asset, (totals.get(fee_asset) ?? 0n) + amount);
    }
    if (next.next_offset === null) break;
    offset = next.next_offset;
  }
  if (digests.size !== page.total || orders.size > orderCount) throw Error("INCOMPLETE_FILL_HISTORY");
  return [...totals].sort(([a], [b]) => a === b ? 0 : a < b ? -1 : 1)
    .map(([asset, amount]) => ({ asset, amount: decimal(amount) }));
}
