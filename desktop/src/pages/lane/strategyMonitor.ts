import type { OperatorReceipt, OperatorStatus } from "../../api";
import type { FundingBook } from "../../fundingApi";

export type MonitorStateKind = "running" | "stopped" | "pending" | "unknown";
export type MonitorState = { kind: MonitorStateKind; code: string };

export type StrategyMonitorItem = {
  key: string;
  strategyId: string;
  book?: FundingBook;
  current?: OperatorReceipt;
  receipts: OperatorReceipt[];
};

export function isStrategyReceipt(receipt: OperatorReceipt) {
  return !["personal-account", "personal-order"].includes(receipt.strategy)
    && receipt.kind !== "SINGLE_EXECUTION";
}

export function buildMonitorItems(
  account: string,
  receipts: readonly OperatorReceipt[],
  books: readonly FundingBook[],
): StrategyMonitorItem[] {
  const scoped = receipts.filter(receipt => receipt.account === account && isStrategyReceipt(receipt));
  const used = new Set<string>();
  const items: StrategyMonitorItem[] = books.filter(book => book.strategy_id !== "desk-tickets").map(book => {
    // A replacement can reuse both the strategy and the allocation. Neither
    // alone identifies the contract whose controls belong on this card.
    const related = scoped.filter(receipt =>
      !!book.contract && receipt.contract_id === book.contract
      && receipt.strategy === book.strategy_id
      && (!receipt.allocation_id || receipt.allocation_id === book.allocation_id)
    ).sort((a, b) => b.submitted - a.submitted);
    for (const receipt of related) used.add(receipt.id);
    const current = related[0];
    return {
      key: `book:${account}:${book.allocation_id}`,
      strategyId: book.strategy_id,
      book,
      current,
      receipts: related,
    };
  });
  const groups = new Map<string, OperatorReceipt[]>();
  for (const receipt of scoped) {
    if (used.has(receipt.id)) continue;
    const key = JSON.stringify([account, receipt.strategy, receipt.contract_id || null,
      receipt.contract_id ? receipt.allocation_id ?? null : receipt.id]);
    const rows = groups.get(key) ?? [];
    rows.push(receipt);
    groups.set(key, rows);
  }
  for (const [key, rows] of groups) {
    rows.sort((a, b) => b.submitted - a.submitted);
    items.push({
      key: `receipts:${key}`,
      strategyId: rows[0].strategy,
      current: rows[0],
      receipts: rows,
    });
  }
  return items;
}

export function classifyContract(status?: OperatorStatus): MonitorState {
  if (!status) return { kind: "unknown", code: "no_observation" };
  if (status.stopped === true) {
    return status.stop_durable === true
      ? { kind: "stopped", code: "stopped" }
      : { kind: "unknown", code: "stop_unconfirmed" };
  }
  if (status.restored !== true) return { kind: "pending", code: "restoring" };
  if (status.draining) return { kind: "pending", code: "draining" };
  if (status.ticket_wait) return { kind: "pending", code: "waiting_send" };
  if (status.lease_active === true && ["AUTHORIZED", "SCOPED_RESTART_AUTHORIZED"].includes(status.send_control)) {
    return { kind: "running", code: status.reducing ? "reducing" : "authorized" };
  }
  return { kind: "pending", code: "send_inactive" };
}

export function closedFundingReceipt(status: string, t: (zh: string, en: string) => string) {
  const reason: Record<string, string> = {
    POSITION_TRANSFER_NOT_SENT: t("本机未发送持仓划拨请求。", "The transfer request was not sent."),
    POSITION_TRANSFER_REJECTED: t("持仓划拨未获批准或确认已过期。", "The transfer was rejected or the review expired."),
    POSITION_RENEWAL_TIMEOUT: t("授权续期响应超时，结果待核实。", "Authorization renewal timed out. Its outcome is unconfirmed."),
    POSITION_RENEWAL_UNVERIFIED: t("未能核实授权续期结果。", "Authorization renewal could not be verified."),
    POSITION_RENEWAL_REJECTED: t("授权续期被拒绝。", "Authorization renewal was rejected."),
    POSITION_RENEWAL_STALE: t("授权确认已过期或条件已变化。", "The review expired or its terms changed."),
    POSITION_RENEWAL_CONFLICT: t("本次续期与已有授权记录冲突。", "This renewal conflicts with an existing authorization record."),
  };
  return Object.prototype.hasOwnProperty.call(reason, status) ? reason[status] + t("未划拨持仓，策略未启动，订单未发送。本次请求已结束，不会自动重试。", " No holdings moved. The strategy did not start and no order was sent. This request is closed and will not retry.") : "";
}

export function receiptFallbackState(receipt?: OperatorReceipt, bookBacked = false): MonitorState {
  const state = receipt?.receipt ?? "";
  if (closedFundingReceipt(state, z => z)) return { kind: "stopped", code: state };
  if (["SUBMISSION_PENDING", "FUNDING_PENDING", "AWAITING_JOURNAL"].includes(state)) {
    return { kind: "pending", code: "submission_pending" };
  }
  if (["REJECTED", "STALE", "FUNDING_REVIEW_REQUIRED", "POSITION_RENEWAL_REJECTED", "PREFLIGHT_NOT_SUBMITTED"].includes(state)) {
    return { kind: "stopped", code: "not_accepted" };
  }
  return { kind: "unknown", code: bookBacked ? "no_receipt" : "no_current_book" };
}

export function displayAmount(value: unknown): string | null {
  if (typeof value !== "string" || !/^-?\d+(?:\.\d+)?$/.test(value)) return null;
  const negative = value.startsWith("-");
  const unsigned = negative ? value.slice(1) : value;
  const [units, fraction] = unsigned.split(".");
  const grouped = units.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return (negative && /[1-9]/.test(unsigned) ? "-" : "") + grouped + (fraction ? "." + fraction : "");
}

export function amountTone(value: unknown): "gain" | "loss" | "flat" {
  if (typeof value !== "string" || !/^-?\d+(?:\.\d+)?$/.test(value)) return "flat";
  if (/[1-9]/.test(value.replace("-", "")) && !value.startsWith("-")) return "gain";
  if (/[1-9]/.test(value.replace("-", "")) && value.startsWith("-")) return "loss";
  return "flat";
}

export function fromNanoseconds(value: unknown): number | undefined {
  if (value == null) return undefined;
  const number = Number(String(value).slice(0, -6));
  if (typeof value === "string" && value.length > 6) return Number.isFinite(number) ? number : undefined;
  const milliseconds = Number(value) / 1e6;
  return Number.isFinite(milliseconds) ? milliseconds : undefined;
}
