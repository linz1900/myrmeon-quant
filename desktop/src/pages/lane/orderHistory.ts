import type { OperatorHistoryPage } from "../../api";

// Compare stable journal evidence only. Each read has a new observation time.
export function orderPage(page: OperatorHistoryPage, id: string, offset: number, expected?: string) {
  const next = page.next_offset;
  if (page.id !== id || page.offset !== offset || !Array.isArray(page.data) ||
      (page.section != null && page.section !== "orders") ||
      (next !== null && (!Number.isSafeInteger(next) || next <= offset || next !== offset + page.data.length))) {
    throw Error("HISTORY_BINDING_MISMATCH");
  }
  const scope = page.order_scope;
  const scoped = page.source === "journal" && (scope === "LIVE_CONTRACT" ? !!page.contract_id :
    !page.contract_id && (scope === "LIVE_MANUAL_BOOK" || scope === "LIVE_STRATEGY"));
  const binding = scoped && page.coverage === "LANE_JOURNAL_STREAM" &&
    typeof page.journal_stream === "string" && page.journal_stream.trim() &&
    typeof page.durable_digest === "string" && /^[0-9a-f]{64}$/.test(page.durable_digest) &&
    Number.isSafeInteger(page.durable_prefix) && page.durable_prefix! > 0
    ? JSON.stringify([id, scope, page.contract_id, page.strategy_version, page.coverage,
        page.journal_stream, page.durable_prefix, page.durable_digest, page.financial_revision])
    : undefined;
  const metrics = binding ? page.execution_metrics : null;
  return { page, binding, changed: expected !== undefined && binding !== expected, metrics };
}

// Trade IDs are identifiers. Do not round long strings through a JS number.
export function venueTradeId(venue: unknown, event: Record<string, unknown>): string | undefined {
  const id = event.native_trade_id;
  if (venue !== "binance" || event.stage !== "FILL_APPLIED" || typeof id !== "string" ||
      !/^(0|[1-9][0-9]{0,19})$/.test(id) || (id.length === 20 && id > "18446744073709551615")) {
    return undefined;
  }
  return id;
}
