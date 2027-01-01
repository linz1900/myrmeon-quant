import { invoke } from "@tauri-apps/api/core";

// Typed wrappers only: the window cannot name a bridge method, path or program.
// Payloads are validated again in Rust and by the private Python adapter.

export type Fault = { code: string; detail: string; context?: Record<string, unknown> };
export class FaultError extends Error {
  code: string;
  detail: string;
  context?: Record<string, unknown>;
  constructor(fault: Fault) {
    super(fault.detail ? `${fault.code}: ${fault.detail}` : fault.code);
    this.name = "FaultError";
    this.code = fault.code;
    this.detail = fault.detail;
    this.context = fault.context;
  }
}

export type CaptureSummary = {
  key: string;
  capture_id: string;
  venue: string | null;
  instrument: string | null;
  feed: string | null;
  phase: string | null;
  status: string;
  verified: boolean;
  started_at_ns: string | number | null;
  ended_at_ns: string | number | null;
  last_market_at_ns: string | number | null;
  individual_trades: number | null;
  aggregate_trades: number | null;
  book_records: number | null;
  quotes: number | null;
  source_gaps: number | null;
  reconnects: number | null;
  error: string | null;
};

export type Candle = {
  opened_ms: number;
  close_ms: number;
  open: string;
  high: string;
  low: string;
  close: string;
  trades: number;
  volume: string | null;
  partial: boolean;
  order_confirmed: boolean;
};

export type CandleSeries = {
  source: string;
  as_of_ms: number;
  interval_ms: number;
  candles: Candle[];
  gaps: [number, number][];
};

export type MarketSeries = {
  source_ref: Record<string, unknown>;
  window: Record<string, string | number | null>;
  interval_ms: number;
  series: CandleSeries | null;
  quality: { status: string; issues?: string[]; clock?: string; visibility_clock?: string; edge_bars_partial?: boolean };
  counts: Record<string, number>;
  empty_reason: string | null;
  schema: string;
};

export type TradeChannel = "INDIVIDUAL_TRADE" | "TRADE";

export type CaptureHistory = {
  capture_id: string;
  raw_session: string;
  content_sha256: string;
  records: number;
  channels: Record<string, number>;
  chart_channel: TradeChannel | null;
  preview_rows: number;
  rows: Record<string, unknown>[];
  chart_error: string | null;
  empty_reason: string | null;
  market_series: MarketSeries | null;
};

export type RunRow = {
  task_id: string;
  state: string;
  strategy_id: string | null;
  strategy_version: string | null;
  created_at_ns: string | number | null;
  outcome_status: string | null;
  result_may_be_presented_as_complete: boolean | null;
  result_verdict: string | null;
};

export type ReplayEntry = {
  logical_order_id:string; instrument:string; side:string; limit_price:string; qty:string | null;
  buy_budget?: {max_total:string} | null; filled_qty:string; state:string;
  created_at_ns:string | number; arrived_at_ns:string | number | null;
  venue_disposition:string | null; report_visible_at_ns:string | number | null;
  fill_count:number; fills: {at_ns:string|number; visible_at_ns:string|number|null;
    qty:string; price:string; fee:string; fee_asset:string; native_trade_id:string}[];
};

export type ReportPayload = {
  task: Record<string, unknown>;
  report: {
    study_outcome?: string;
    venue_dispositions?: string[];
    entries?: ReplayEntry[];
    report_sha256?: string;
    execution_scope?: { venue: string; product: string; instrument: string };
    equity_summary?: Record<string, string | number | null>;
    outcome?: { status?: string; reason?: string };
    data_quality?: { sources?: Record<string, unknown>[] };
    fees?: string;
    prediction_settlement?: Record<string, unknown>;
    fills?: number;
    orders?: number;
    chart_error?: string;
  } | null;
  series: MarketSeries | null;
};

function normalise(error: unknown): Error {
  const fault = error as Partial<Fault> | null;
  if (fault && typeof fault === "object" && typeof fault.code === "string") {
    return new FaultError({ code: fault.code, detail: fault.detail ?? "", context: fault.context });
  }
  return new Error(String(error));
}

export function captureTrash() {
  return invoke<{ items: import("./marketOverview").Dataset[] }>("capture_trash");
}

export function manageCapture(input: {
  action: "TRASH" | "RESTORE" | "PURGE"; key: string; capture_id: string; revision: string;
}) {
  return invoke<{ ok: boolean }>("capture_manage", { input });
}

export async function capturesList(): Promise<{ captures: CaptureSummary[]; warnings: string[] }> {
  try {
    type Page = { captures: CaptureSummary[]; warnings: string[]; next_offset?: number | null; revision?: string };
    let page = await invoke<Page>("captures_list");
    const { captures, warnings, revision } = page;
    while (page.next_offset != null) {
      if (!revision || page.next_offset !== captures.length || !page.captures.length) throw Error("INVALID_CAPTURE_PAGE");
      page = await invoke<Page>("captures_list", { offset: page.next_offset, revision });
      if (page.revision !== revision) throw Error("CAPTURE_LIST_CHANGED");
      captures.push(...page.captures);
    }
    return { captures, warnings };
  } catch (error) {
    throw normalise(error);
  }
}

export type ImportRow = {
  channels?: string[]; gaps?: number | null;
  integrity?: "VERIFIED" | "INVALID" | "UNKNOWN"; usable?: boolean;
  source_id?: string | null; instrument?: string | null;
  receipt_sha256: string; raw_sha256: string; revision: number; trashed: boolean;
  status: "NORMALIZED" | "RAW_ONLY" | "REJECTED";
  provider: string | null; source: string | null; symbol: string | null;
  venue: string | null; listing: string | null; format: string | null;
  rows: number; field_count: number; mapped_count: number; bytes: number;
  first_ns: string | null; last_ns: string | null;
};

export type ImportField = {
  field: string; usage: "MAPPED" | "RETAINED_ONLY" | "UNVERIFIED"; target: string | null;
  present: number; missing: number; null: number; empty: number;
};

type ImportPage<T> = { items: T[]; next_offset: number | null };
const importCount = (n: number) => Number.isSafeInteger(n) && n >= 0;
const importTime = (s: string | null) => s === null || (typeof s === "string" && /^-?\d{1,20}$/.test(s));

function checkImport(valid: unknown): asserts valid {
  if (!valid) throw new FaultError({ code: "IMPORTS_UNAVAILABLE", detail: "" });
}

function validImportRow(row: ImportRow, trashed: boolean) {
  return row && isDigest(row.receipt_sha256) && isDigest(row.raw_sha256) && row.trashed === trashed
    && importCount(row.revision) && row.revision > 0 && ["NORMALIZED", "RAW_ONLY", "REJECTED"].includes(row.status)
    && [row.provider, row.source, row.symbol, row.venue, row.listing, row.format].every(v => v === null || typeof v === "string")
    && [row.rows, row.field_count, row.mapped_count, row.bytes].every(importCount)
    && (row.source_id == null || typeof row.source_id === "string")
    && (row.instrument == null || typeof row.instrument === "string")
    && (row.channels === undefined || (Array.isArray(row.channels) && row.channels.every(c => typeof c === "string")))
    && (row.gaps == null || importCount(row.gaps))
    && row.mapped_count <= row.field_count && importTime(row.first_ns) && importTime(row.last_ns);
}

async function importPage<T>(input: { action: "list"; query: string; trashed: boolean }
  | { action: "fields"; receipt_sha256: string }, offset: number, limit: number): Promise<ImportPage<T>> {
  checkImport(importCount(offset) && offset <= 100000 && importCount(limit) && limit > 0 && limit <= 50);
  try {
    const page = await invoke<ImportPage<T>>("market_imports", { input: { ...input, offset, limit } });
    checkImport(Array.isArray(page?.items) && page.items.length <= limit && (page.next_offset === null
      || (page.items.length > 0 && page.next_offset === offset + page.items.length && page.next_offset <= 100000)));
    return page;
  } catch (error) { throw normalise(error); }
}

export async function listImports(query: string, trashed: boolean, offset: number, limit: number) {
  checkImport(typeof query === "string" && query.length <= 128 && typeof trashed === "boolean");
  const page = await importPage<ImportRow>({ action: "list", query, trashed }, offset, limit);
  checkImport(page.items.every(row => validImportRow(row, trashed))
    && new Set(page.items.map(row => row.receipt_sha256)).size === page.items.length);
  return page;
}

export async function importFields(receipt: string, offset: number, limit: number) {
  checkImport(isDigest(receipt));
  const page = await importPage<ImportField>({ action: "fields", receipt_sha256: receipt }, offset, limit);
  checkImport(page.items.every(item => item && typeof item.field === "string"
    && ["MAPPED", "RETAINED_ONLY", "UNVERIFIED"].includes(item.usage)
    && (item.target === null || typeof item.target === "string")
    && [item.present, item.missing, item.null, item.empty].every(importCount)));
  return page;
}

export async function changeImport(row: ImportRow, action: "trash" | "restore") {
  checkImport((action === "trash" || action === "restore") && validImportRow(row, action === "restore"));
  const input = { action, receipt_sha256: row.receipt_sha256, expected_revision: row.revision };
  try {
    const next = await invoke<ImportRow>("market_imports", { input });
    checkImport(validImportRow(next, !row.trashed) && next.receipt_sha256 === row.receipt_sha256
      && next.raw_sha256 === row.raw_sha256 && next.revision === row.revision + 1);
    return next;
  } catch (error) { throw normalise(error); }
}

export async function captureHistory(
  key: string,
  stepMs: number | null,
  channel: TradeChannel | null = null,
): Promise<CaptureHistory> {
  try {
    return (await invoke("captures_history", { key, channel, stepMs })) as CaptureHistory;
  } catch (error) {
    throw normalise(error);
  }
}

export async function experimentRequest<T>(action: "series" | "list" | "read" | "record" | "segments" | "select" | "events" | "study" | "freeze" | "evaluate", input: object): Promise<T> {
  try {
    return await invoke<T>("research_experiments", { action, input });
  } catch (error) {
    throw normalise(error);
  }
}

export const localOperations = ["OBSERVE", "BACKTEST", "PAPER", "LIVE"] as const;
export const capabilityFlags = ["supported", "configured", "authorized", "ready"] as const;
type Capability = Record<typeof capabilityFlags[number], boolean> & { reason: string };
type LocalMarket = {
  name?: string; data_source?: string; provider?: string;
  id: string; venue: string; listing: string; native: string | null;
  base: string; quote: string; model: string; revision: string;
  as_of_ns: string; status: string; terms_sha256: string;
  operations: Record<typeof localOperations[number], Capability>;
};
export type LocalCapabilities = {
  schema: "local-market-capabilities/1" | "local-market-capabilities/2";
  scope: "PAPER";
  catalog_sha256: string;
  capabilities_sha256: string;
  markets: LocalMarket[];
};

const isDigest = (value: unknown) => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
const isLabel = (value: unknown) => typeof value === "string" && value.length > 0;

function validMarket(market: LocalMarket) {
  return market && [market.id, market.venue, market.listing, market.base, market.quote, market.model,
    market.revision, market.as_of_ns, market.status].every(isLabel)
    && /^\d{1,19}$/.test(market.as_of_ns) && BigInt(market.as_of_ns) <= 9223372036854775807n
    && (market.native === null || isLabel(market.native)) && isDigest(market.terms_sha256)
    && localOperations.every(name => {
      const op = market.operations?.[name];
      return op && capabilityFlags.every(key => typeof op[key] === "boolean") && isLabel(op.reason)
        && op.ready === (op.reason === "READY")
        && (!op.ready || (op.supported && op.configured && op.authorized))
        && (name !== "LIVE" || capabilityFlags.every(key => !op[key]));
    });
}

export async function localMarketCapabilities(expectedSha256?: string): Promise<LocalCapabilities> {
  try {
    const input = expectedSha256 === undefined ? {} : { expected_sha256: expectedSha256 };
    const reply = await invoke<LocalCapabilities>("research_local_markets", { input });
    const sources = reply?.schema === "local-market-capabilities/2";
    if ((!sources && reply?.schema !== "local-market-capabilities/1") || reply.scope !== "PAPER"
        || !isDigest(reply.catalog_sha256) || !isDigest(reply.capabilities_sha256)
        || !Array.isArray(reply.markets) || !reply.markets.length || !reply.markets.every(validMarket)
        || !reply.markets.every(m => sources
          ? isLabel(m.data_source) && isLabel(m.name) && isLabel(m.provider)
          : m.data_source === undefined && m.name === undefined && m.provider === undefined)
        || new Set(reply.markets.map(market => market.id)).size !== reply.markets.length) {
      throw new FaultError({ code: "LOCAL_MARKETS_INVALID", detail: "" });
    }
    if (expectedSha256 !== undefined && reply.capabilities_sha256 !== expectedSha256) {
      throw new FaultError({ code: "LOCAL_MARKETS_STALE", detail: "" });
    }
    return reply;
  } catch (error) {
    throw normalise(error);
  }
}

export type LocalStudy = {
  market_id: string; operation: "OBSERVE" | "BACKTEST"; status: "FRESH" | "COMPLETE" | "PENDING";
  quote: string; samples: number | null; spread: string | null;
  ema_fast: string | null; ema_slow: string | null;
  trades: number | null; fees: string | null; equity: string | null; pnl: string | null; pending: number | null;
  queued?: number; omitted?: number;
  realized?: string; pending_sale_pnl?: string; unrealized?: string | null;
  open_cost?: string; posted_fees?: string;
};

export async function runLocalStudy(
  snapshot: LocalCapabilities, marketId: string, operation: "OBSERVE" | "BACKTEST",
): Promise<LocalStudy> {
  const market = snapshot.markets.find(m => m.id === marketId);
  const invalid = () => new FaultError({ code: "LOCAL_MARKETS_INVALID", detail: "" });
  if (!market || !isDigest(snapshot.capabilities_sha256) || !["OBSERVE", "BACKTEST"].includes(operation)
      || !market.operations[operation].ready) throw invalid();
  const input = { market_id: market.id, operation, expected_sha256: snapshot.capabilities_sha256 };
  try {
    const r = await invoke<LocalStudy>("research_local_study", { input });
    const count = (n: unknown) => typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
    const amount = (n: unknown) => typeof n === "string" && /^-?\d+(\.\d+)?$/.test(n);
    if (r?.market_id !== market.id || r.operation !== operation || r.quote !== market.quote
        || ![r.spread, r.ema_fast, r.ema_slow, r.fees, r.equity, r.pnl].every(v => v === null || amount(v))) {
      throw invalid();
    }
    const security = operation === "BACKTEST" && market.model === "cash-security/1";
    const costs = [r.realized, r.pending_sale_pnl, r.open_cost, r.posted_fees];
    if (security ? !costs.every(amount) || (r.unrealized === null ? !r.omitted : !amount(r.unrealized) || !!r.omitted)
        : [...costs, r.unrealized].some(value => value !== undefined)) throw invalid();
    if (operation === "OBSERVE") {
      if (r.status !== "FRESH" || !count(r.samples) || r.trades !== null || r.pending !== null
          || r.fees !== null || r.equity !== null || r.pnl !== null
          || r.queued !== undefined || r.omitted !== undefined) throw invalid();
    } else if (!["PENDING", "COMPLETE"].includes(r.status) || !count(r.trades)
        || (r.pending !== null && !count(r.pending)) || !count(r.queued ?? 0) || !count(r.omitted ?? 0)
        || (r.status === "PENDING") !== ((r.pending ?? 0) > 0 || (r.queued ?? 0) > 0)
        || ((r.omitted ?? 0) > 0 && (r.equity !== null || r.pnl !== null))
        || r.samples !== null || r.spread !== null || r.ema_fast !== null || r.ema_slow !== null) {
      throw invalid();
    }
    return r;
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchRuns(strategyId?: string): Promise<{ runs: RunRow[] }> {
  try {
    return (await invoke("research_runs", {strategyId: strategyId ?? null})) as { runs: RunRow[] };
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchCancel(taskId: string): Promise<void> {
  try {
    const receipt = await invoke<{task_id: string; requested: boolean}>("research_cancel", { taskId });
    if (receipt?.task_id !== taskId || receipt.requested !== true) throw new Error("MCP_REPLY_INVALID");
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchReport(taskId: string, stepMs: number): Promise<ReportPayload> {
  try {
    return (await invoke("research_report", { taskId, stepMs })) as ReportPayload;
  } catch (error) {
    throw normalise(error);
  }
}

export type OutboxRecord = {
  command_id: string;
  state: "RESERVED" | "UNSENT" | "PENDING" | "UNKNOWN" | "ACCEPTED" | "REJECTED";
  task_id: string | null;
  error: string | null;
  detail: string | null;
  created_at_ns: string | number;
  payload_sha256?: string;
};

export type PreparedExample = {
  provenance: string | null;
  submit: Record<string, unknown>;
};

export async function prepareExample(): Promise<PreparedExample> {
  try {
    return (await invoke("research_prepare_example")) as PreparedExample;
  } catch (error) {
    throw normalise(error);
  }
}

export async function submitBacktest(
  submit: Record<string, unknown>,
  track: (commandId: string) => void,
  current: () => boolean,
): Promise<OutboxRecord> {
  // Bind both calls to the same snapshot. A failed reservation never dispatches.
  const snapshot = structuredClone(submit);
  const reserved = await invoke<OutboxRecord>("research_reserve", { submit: snapshot })
    .catch(error => { throw normalise(error); });
  const commandId = reserved.command_id;
  if (reserved.state !== "RESERVED" || !/^desk-[0-9a-f]{32}$/.test(commandId) ||
      !/^[0-9a-f]{64}$/.test(reserved.payload_sha256 ?? "")) {
    throw new Error("RESERVATION_INVALID");
  }
  if (!current()) throw new Error("INPUTS_CHANGED");
  track(commandId);
  try {
    const reply = await invoke<OutboxRecord>("research_submit", { commandId, submit: snapshot });
    if (reply.command_id === commandId && reply.payload_sha256 === reserved.payload_sha256 &&
        ["PENDING", "UNKNOWN", "REJECTED", "UNSENT", "ACCEPTED"].includes(reply.state) &&
        (reply.state !== "ACCEPTED" || /^task-[0-9a-f]{24}$/.test(reply.task_id ?? ""))) {
      return reply;
    }
  } catch {
    // Host timeout or bridge exit after acceptance. Only query this command.
  }
  return { ...reserved, state: "UNKNOWN" };
}

export async function researchActivity(commandId: string): Promise<OutboxRecord> {
  try {
    const record = await invoke<OutboxRecord>("research_activity", { commandId });
    if (record.command_id !== commandId ||
        (record.state === "ACCEPTED" && !/^task-[0-9a-f]{24}$/.test(record.task_id ?? ""))) {
      throw new Error("COMMAND_RECEIPT_INVALID");
    }
    return record;
  } catch (error) {
    throw normalise(error);
  }
}

export type PendingPage = { pending: OutboxRecord[]; after: string | null; invalid: number };

export async function researchPending(after: string | null): Promise<PendingPage> {
  try {
    return await invoke<PendingPage>("research_pending", { after });
  } catch (error) {
    throw normalise(error);
  }
}

export type DatasetRow = {
  sha256?: string | null;
  dataset_id: string;
  label: string | null;
  format: string | null;
  provenance: string | null;
  availability: string | null;
  channel: string | null;
  venue: string | null;
  product: string | null;
  instrument: string | null;
  alias: string | null;
};

export type StrategyRow = {
  product?: string | null;
  source_alias?: string | null;
  strategy_ref?: string | null;
  registered_at_ns?: string | null;
  latest_registration?: boolean | null;
  origin?: string | null;
  strategy_id: string | null;
  strategy_version: string | null;
  manifest_digest: string | null;
  validation_digest: string | null;
  creator: string | null;
  created_at_ns: string | number | null;
};

export type TargetRow = {
  target_id: string;
  venue: string | null;
  product: string | null;
  instrument: string | null;
  base: string | null;
  quote: string | null;
};

export async function bridgeHello(): Promise<Record<string, unknown>> {
  try {
    return (await invoke("bridge_hello")) as Record<string, unknown>;
  } catch (error) {
    throw normalise(error);
  }
}

type DatasetPage = { datasets: DatasetRow[]; total: number; offset: number; limit: number };

export async function researchDatasets(query: string, offset: number, limit: number): Promise<DatasetPage> {
  try {
    const page = await invoke<DatasetPage>("research_datasets", { query, offset, limit });
    if (!Array.isArray(page?.datasets) || page.offset !== offset || page.limit !== limit ||
        !Number.isSafeInteger(page.total) || page.total < 0 ||
        page.datasets.length !== Math.min(limit, Math.max(0, page.total - offset))) {
      throw Error("DATASET_CATALOG_INVALID");
    }
    return page;
  } catch (error) {
    throw normalise(error);
  }
}

export async function registerDataset(input: {
  dataset_id: string; label: string; format: string; provenance: string;
  rules_version: string; binding: Record<string, unknown>; content_base64: string;
}): Promise<{ dataset_id: string; sha256: string }> {
  try {
    return (await invoke("research_dataset_register", {
      datasetId: input.dataset_id,
      label: input.label,
      format: input.format,
      provenance: input.provenance,
      rulesVersion: input.rules_version,
      binding: input.binding,
      contentBase64: input.content_base64,
    })) as { dataset_id: string; sha256: string };
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchStrategies(): Promise<{ strategies: StrategyRow[] }> {
  try {
    return (await invoke("research_strategies")) as { strategies: StrategyRow[] };
  } catch (error) {
    throw normalise(error);
  }
}

export async function composeStrategy(definition: Record<string, unknown>): Promise<{ strategy_ref: string }> {
  try {
    return (await invoke("research_strategy_compose", { definition })) as { strategy_ref: string };
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchTargets(): Promise<{ targets: TargetRow[] }> {
  try {
    return (await invoke("research_targets")) as { targets: TargetRow[] };
  } catch (error) {
    throw normalise(error);
  }
}

export async function registerTarget(input: {
  target_id: string; execution_scope: Record<string, string>; base: string; quote: string;
  capital: string; fee_bps: number;
  prediction_settlement?: { available_at_ns: string; payout_per_share: string; evidence: string };
}): Promise<{ target_id: string }> {
  try {
    return (await invoke("research_target_register", {
      targetId: input.target_id,
      executionScope: input.execution_scope,
      base: input.base,
      quote: input.quote,
      capital: input.capital,
      feeBps: input.fee_bps,
      predictionSettlement: input.prediction_settlement ?? null,
    })) as { target_id: string };
  } catch (error) {
    throw normalise(error);
  }
}

export type AccountStatus = {
  account_id: string;
  venue: string | null;
  product: string | null;
  environment: string | null;
  state: string | null;
  revision: number | null;
  live_enabled: boolean | null;
  verification: string | null;
  account_scope: string | null;
  last_verified_at_ns: string | number | null;
};

export type AccountObservation = {
  identity: string | null;
  last_matched_at_ns: string | number | null;
  identity_comparison: string | null;
  credential_revision: number | null;
  last_attempt_at_ns: string | number | null;
  last_error: string | null;
  balances: { observed_at_ns: string | number | null; status: string | null; current: boolean;
    account_type: string | null;
    assets: { asset: string; free?: string; locked?: string; wallet?: string; available?: string;
      cross_wallet?: string; cross_pnl?: string }[]; count: number };
  summary: {
    asset: string;
    cash: string;
    locked: string | null;
    available: string | null;
    portfolio: string | null;
    positions_value: string | null;
    portfolio_note?: string;
    locked_orders: number | null;
  } | null;
  open_orders: {
    count: number; status: string | null; error: string | null;
    rows: { id: string | null; side: string | null; price: string | null; original_size: string | null; size_matched: string | null; outcome: string | null }[];
  } | null;
  collateral: {
    current: boolean;
    asset: string; amount: string | null; raw: string | null; decimals: number;
    observed_at_ns: string | number | null; status: string | null; error: string | null;
  } | null;
  positions: {
    complete: boolean; last_complete_at_ns?: string | number | null;
    count: number; open: number; observed_at_ns: string | number | null; status: string | null; error: string | null;
    rows: {
      symbol?: string; side?: string; entry_price?: string; mark_price?: string;
      title?: string | null; event_slug?: string | null; outcome?: string | null; size: string | null;
      current_value?: string | null; entry_cost?: string | null; avg_price?: string | null;
      current_price?: string | null; realized_pnl?: string | null; unrealized_pnl: string | null;
      total_pnl?: string | null; percent_pnl?: string | null; redeemable?: boolean | null; archived?: boolean | null;
    }[];
  } | null;
  segments: Record<string, { status: string | null; observed_at_ns: string | number | null; error: string | null }>;
};

export async function accountsStatus(): Promise<{ accounts: AccountStatus[]; at_rest: string | null }> {
  try {
    return (await invoke("accounts_status")) as { accounts: AccountStatus[]; at_rest: string | null };
  } catch (error) {
    throw normalise(error);
  }
}

export async function accountsObservations(): Promise<{ accounts: Record<string, AccountObservation> }> {
  try {
    return (await invoke("accounts_observations")) as { accounts: Record<string, AccountObservation> };
  } catch (error) {
    throw normalise(error);
  }
}

export type AccountRefreshResult = {
  ok: boolean; account: string; error?: string; detail?: string;
  local?: {state: "unavailable"} | {state: "queued"; writer: string; ticket: number; revision: number; epoch: number;
    review_before?: NonNullable<NonNullable<PersonalAccountStatus["service_control"]>["order_isolation"]>};
};
export async function accountsRefresh(account: string): Promise<AccountRefreshResult> {
  try {
    return (await invoke("accounts_refresh", { account })) as { ok: boolean; account: string; error?: string; detail?: string };
  } catch (error) {
    throw normalise(error);
  }
}

export async function accountSetupStart(venue: string, product: string, account?: string): Promise<{ started: boolean; venue: string; product: string }> {
  try {
    return (await invoke("accounts_setup_start", { venue, product, account: account ?? null })) as { started: boolean; venue: string; product: string };
  } catch (error) {
    throw normalise(error);
  }
}

export type AccountStopEvidence = {
  service_closed: boolean | null;
  gateway_closed: boolean | null;
  local_revoked: boolean | null;
  journal_persisted: boolean | null;
  emergency: boolean;
  sequence: string | null;
  command_id: string | null;
  observed_at_ms: number;
};

export function personalAccountStop(account: string, target: string, commandId: string) {
  return invoke<{account_id: string; registration: string; command_id: string; evidence: AccountStopEvidence | null}>(
    "personal_account_stop", { account, target, commandId },
  ).catch(error => { throw normalise(error); });
}

export type AccountCash = {
  asset: string; available: string; venue_free: string | null;
  reserved: string; external_hold?: string | null; external_fee_bound?: string | null;
  desk_free?: string; shared_free?: string; ledger_free: string;
};

export type PersonalAccountStatus = {
  stop_target?: string;
  stop_registration?: string;
  stop_observation?: AccountStopEvidence;
  trading_authorized?: boolean;
  account_id: string;
  alias: string;
  venue: string;
  product: string;
  environment: string;
  credential_revision: number | null;
  credential_state: string;
  market_data_disconnected?: boolean;
  service_status: "available" | "not_enabled" | "needs_repair" | "offline" | "needs_review"
    | "maintenance_stopped" | "emergency_stopped" | "stopped" | "control_unavailable" | "sync_unverified";
  allowed_actions: string[];
  detail: string | null;
  database_issue?: string | null;
  missing_evidence?: string[];
  recovery_conflicts?: string[];
  last_sync_at_ns: string | number | null;
  resumed_strategies?: string[];
  local_read?: {finished: number; matched: number; trusted: boolean; expires_at_ms?: number | null;
    cash?: AccountCash | null};
  service_control: {
    send_control: string | null;
    stopped: boolean | null;
    gateway_stopped: boolean | null;
    restore_epoch: number | null;
    restore_reason: string | null;
    recovery_basis?: string | null;
    personal_review_ready?: boolean;
    economic_restore_complete?: boolean;
    order_review?: { unknown_count?: number; conflict_count?: number; reasons?: string[] };
    active_stop?: "MAINTENANCE" | "EMERGENCY" | null;
    order_isolation?: {
      shared_dependency?: string;
      history_status?: "PENDING" | "CHECKING" | "RETRY_PENDING" | "AWAITING_EVIDENCE" | "VERIFIED" | "CONFLICT";
      history_shared_conflict?: boolean;
      history_attempts?: number;
      history_retry_after_ms?: number;
      stage?: string;
      field?: string;
      scope?: string;
      local_ref?: string;
      retryable?: boolean;
      legacy_missing_position?: number;
      legacy_missing_gross?: number;
      held_count?: number;
      attempts?: number;
      retrying?: boolean;
      retry_after_ms?: number;
      last_result?: string;
      last_failure?: string;
    } | null;
    current_resources_required?: boolean | null;
    account_sync_ready?: boolean;
    recovery_proof?: {
      local_order_coverage?: boolean;
      account_history?: boolean;
      reverse_inventory?: boolean;
    } | null;
    journal_durable: number | null;
    writer_instance_id?: string | null;
  } | null;
  ticket_defaults?: {
    venue: string; product: string; base: string | null; quote: string | null; instrument: string | null;
    spot_pair_scope?: boolean; spot_pair_review?: boolean; max_account_position_notional?: string | null;
    capital: string | null; max_order: string | null; max_position_notional: string | null;
    min_order_notional: string | null; max_in_flight_notional: string | null;
    max_open_orders: number | string | null; price_band_bps: number | null;
    limit_evidence?: Record<string, { source: string; state: "FINITE" | "DISABLED" | "UNKNOWN"; value: string | number | null }>;
    fee_upper_bps: number | null;
    initial_margin_bps: number | null; maintenance_margin_bps: number | null;
    sources: Record<string, string | null>;
    claims: { market: Record<string, unknown>; asset_id: string; tick_size: string; fee_upper_bps: number }[];
  };
};

export async function personalAccounts(): Promise<{ schema: string; accounts: PersonalAccountStatus[] }> {
  try {
    return (await invoke("personal_accounts")) as { schema: string; accounts: PersonalAccountStatus[] };
  } catch (error) {
    throw normalise(error);
  }
}

type OrderFailure = { source: string; stage?: string; category: string; code?: string };

export type PersonalActivity = {
  schema: string;
  pending_only?: boolean;
  account: string;
  orders: Record<string, unknown>[];
  requests: {
    receipt_id?: string; request_id: string; state: string; reason?: string | null;
    failure?: OrderFailure | null;
    write?: string; liability?: string; _snapshot_revision?: string; available_actions?: string[];
    phase?: string | null; order_id?: string | null; _activity_ns?: string;
    original_terms?: {
      venue: string; product: string; instrument: string; side: string; order_type: string;
      quantity: string; quantity_kind: string; price?: string; time_in_force?: string;
      deadline_ns: string; wait_policy: string; reduce_only?: boolean; max_order?: string;
      fee_upper_bps?: number;
    };
  }[];
  complete: boolean;
  unverified: string[];
  reason?: string | null;
  observed_at_ns: string | number | null;
  revision?: string;
  scope?: Record<string, unknown>;
  next_cursor?: string | null;
};

export async function personalActivity(account: string, cursor: string | null = null, limit = 25, pendingOnly = false): Promise<PersonalActivity> {
  try {
    return (await invoke("personal_activity", { account, cursor, limit, pendingOnly })) as PersonalActivity;
  } catch (error) {
    throw normalise(error);
  }
}

export type ReportRevision = { id: string; sha256: string };

export type ReportRow = ReportRevision & {
  title: string;
  strategy_id: string | null;
  strategy_version: string | null;
  market: string | null;
  task_ids: string[];
  created_at: string | null;
  bytes: number;
  modified_at_ns: number | string;
  excerpt: string;
};

export type ReportDetail = ReportRevision & { markdown: string; bytes: number; task_ids: string[] };
export type ReportPage = {
  root: string;
  reports: ReportRow[];
  diagnostics: Record<string, { code: string }>;
  offset: number;
  limit: number;
  total: number;
};

export async function researchReports({ offset = 0, limit = 400, strategyId, taskIds = [] }: {
  offset?: number; limit?: number; strategyId?: string; taskIds?: string[];
} = {}): Promise<ReportPage> {
  try {
    return (await invoke("research_reports", { offset, limit, strategyId, taskIds })) as ReportPage;
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchReportMd(id: string, sha256?: string): Promise<ReportDetail> {
  try {
    return (await invoke("research_report_md", { id, sha256: sha256 ?? null })) as ReportDetail;
  } catch (error) {
    throw normalise(error);
  }
}

export type ReportExport = { saved: boolean; path?: string; bytes?: number };

export async function researchResultExport(input: { taskId: string; sha256: string; verdict: string }): Promise<ReportExport> {
  try {
    return (await invoke("research_result_export", input)) as ReportExport;
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchReportExport({ id, sha256 }: ReportRevision): Promise<ReportExport> {
  try {
    return (await invoke("research_report_export", { id, sha256 })) as ReportExport;
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchExportReveal(): Promise<{ opened: boolean; folder: string }> {
  try {
    return (await invoke("research_export_reveal")) as { opened: boolean; folder: string };
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchReportCopy({ id, sha256 }: ReportRevision): Promise<{ copied: boolean }> {
  try {
    return (await invoke("research_report_copy", { id, sha256 })) as { copied: boolean };
  } catch (error) {
    throw normalise(error);
  }
}

export type LaneRow = {
  responsibilities?: {
    as_of_ms: number; fresh: boolean; sending_stopped?: boolean; stop_durable?: boolean | null;
    orders_state?: string; economic_state?: string; unknown_count?: number; position_count?: number;
    journal_durable?: number; economic_sequence?: number; empty_paper_history?: boolean;
    order_count?: number; pending_fills?: number; settlement_pending?: boolean;
  } | null;
  lane_id: string;
  mode: "PAPER" | "LIVE" | null;
  principal: string | null;
  generation: number | null;
  venue: string | null;
  product: string | null;
  instrument: string | null;
  account: string | null;
  strategies: string[];
  files: { name: string; bytes: number; modified_at_ns: number | string }[];
  modified_at_ns: number | string;
  read_only: boolean;
};

export async function lanesList(): Promise<{ lanes: LaneRow[]; root: string | null; read_only: boolean }> {
  try {
    return (await invoke("lanes_list")) as { lanes: LaneRow[]; root: string | null; read_only: boolean };
  } catch (error) {
    throw normalise(error);
  }
}

export type LaneFault = {
  event_id: string;
  source: string;
  kind: string;
  phase: string;
  reason: string;
  observed_at_ns: string;
  attribution: "RUN" | "SHARED";
  logical_run: string | null;
  mode: string | null;
  scope: string | null;
};

export type LaneFaults = {
  mode: string;
  scope: string;
  logical_run: string;
  run: LaneFault[];
  shared: LaneFault[];
  partial: boolean;
  files_read: number;
};

export function laneFaults(laneId: string) {
  return invoke<LaneFaults>("lane_faults", { laneId }).catch(error => { throw normalise(error); });
}

export type LaneSection = "assets" | "positions" | "orders" | "fills" | "fees" | "risk" | "performance" | "exceptions" | "decisions";

export type LaneRecord = {
  available: boolean;
  error?: string;
  detail?: string;
  status?: string;
  source?: "service" | "journal" | "worker_trace";
  next_offset?: number | null;
  retrieved_at_ns?: number | string;
  data?: unknown;
  view?: unknown;
};

export type SavedInstallation = {
  current?: boolean;
  run_digest?: string;
  transition_blocked?: "PAUSE_LANE_UNAVAILABLE";
  install_id: string;
  strategy_id: string;
  strategy_version: string;
  stage: string;
};

export function laneStrategy(laneId: string, strategyId: string, section: LaneSection, offset: number) {
  return invoke<LaneRecord>("lanes_strategy", { laneId, strategyId, section, offset }).catch((error) => {
    throw normalise(error);
  });
}

export function laneVersions(laneId: string, strategyId: string) {
  return invoke<{ available: boolean; error?: string; detail?: string; data?: unknown }>("lanes_versions", { laneId, strategyId }).catch((error) => {
    throw normalise(error);
  });
}

export function laneLiveHistory(laneId: string, section: LaneSection, offset: number) {
  return invoke<LaneRecord>("lanes_live_history", { laneId, section, offset }).catch((error) => {
    throw normalise(error);
  });
}

export type LaneLiveRecords =
  | { available: true; performance: LaneRecord; assets: LaneRecord; fills: LaneRecord; selected: LaneRecord }
  | { available: false; error: string; detail?: string };

export function laneLiveRecords(laneId: string, section: LaneSection, offset: number) {
  return invoke<LaneLiveRecords>("lanes_live_records", { laneId, section, offset }).catch((error) => {
    throw normalise(error);
  });
}

export function laneInstallations(laneId: string) {
  return invoke<{ available: boolean; error?: string; detail?: string; installations?: SavedInstallation[] }>(
    "lanes_installations", { laneId },
  ).catch((error) => {
    throw normalise(error);
  });
}

export function laneHistory(installId: string, section: LaneSection, offset: number) {
  return invoke<LaneRecord>("lanes_history", { installId, section, offset }).catch((error) => {
    throw normalise(error);
  });
}

export type PaperApproval = {
  approval_ref: string;
  action?: string;
  scope?: string;
  mode?: string;
  approved_by?: string;
  expires_at_ns?: number | string;
  digest?: string;
  strategy_id?: string;
  strategy_version?: string;
  manifest_digest?: string;
};

export type PaperActionReply = {
  available: boolean;
  error?: string;
  detail?: string;
  reply?: unknown;
  approvals?: PaperApproval[];
  pid?: number;
  started?: boolean;
  state?: string;
};

function paperInvoke<T>(command: string, args: Record<string, unknown>) {
  return invoke<T>(command, args).catch((error) => {
    throw normalise(error);
  });
}

export function paperApprovals(laneId: string) {
  return paperInvoke<PaperActionReply>("paper_approvals", { laneId });
}

export function paperStart(laneId: string) {
  return paperInvoke<PaperActionReply>("paper_start", { laneId });
}

export function paperStop(laneId: string, commandId?: string, reason?: string) {
  return paperInvoke<PaperActionReply>("paper_stop", { laneId, commandId: commandId ?? null, reason: reason ?? null });
}

export function paperShutdown(laneId: string) {
  return paperInvoke<PaperActionReply>("paper_shutdown", { laneId });
}

export function paperStrategyStop(laneId: string, strategyId: string, commandId?: string, reason?: string) {
  return paperInvoke<PaperActionReply>("paper_strategy_stop", {
    laneId, strategyId, commandId: commandId ?? null, reason: reason ?? null,
  });
}

export type PaperTransitionReply = {
  available: boolean;
  command_id: string;
  error?: string;
  reason?: string;
  state?: "REVIEWED" | "PAUSE_PENDING" | "RESUME_LAUNCHED";
  approved?: boolean;
  digest?: string;
  generation?: string | number;
  service_epoch?: string | number;
  gateway_approval_ref?: string | null;
  approval_command?: string | null;
};

export function paperTransition(input: {
  laneId: string; strategyId: string; runDigest: string;
  operation: "pause-strategy" | "resume-paused-strategy";
  commandId: string; approvalRef: string | null; gatewayApprovalRef: string | null;
  confirmedDigest: string | null;
}) {
  return paperInvoke<PaperTransitionReply>("paper_transition", input);
}

export function paperInstall(laneId: string, approvalRef: string, request: unknown, commandId?: string) {
  return paperInvoke<PaperActionReply>("paper_install", {
    laneId, approvalRef, request, commandId: commandId ?? null,
  });
}

export function paperActivate(laneId: string, taskId: string, approvalRef: string, commandId?: string) {
  return paperInvoke<PaperActionReply>("paper_activate", {
    laneId, taskId, approvalRef, commandId: commandId ?? null,
  });
}

type DeskReview = { desk_activation?: boolean; adds_strategy?: boolean };
export type InitialFundingRequest = { funding_required: true; asset: string; available: string | null; summary: string; status: 'FUNDING_REQUIRED' };
export type ManualLiveReview = DeskReview & { funding_required?: false; account_funded?: boolean; initial_funding?: boolean; funding_pending?: boolean; market_only?: boolean; account_only?: boolean; id: string; review_sha256: string; summary: string; status: string };
export type OperatorOrder = {
  failure?: OrderFailure | null;
  id: string; revision: string; instrument: string; side: string; order_type: string;
  state: string; price: string; filled: string; quantity: string | null;
  buy_budget?: { total_pusd: string; max_principal_pusd: string };
  quote_budget?: { total: string; max_principal: string };
  budget_asset?: string;
  cancel_state: string | null; cancelable: boolean; writer_started?: boolean; handed_off?: boolean;
  liability?: string; reserved_cash?: string; reserved_qty?: string; reserved_fee?: string; released?: string;
  time_in_force?: string | null; reduce_only?: boolean; position_side?: string | null;
};
export type ExecutionMetrics = {
  orders?: number | null; fills?: number | null; unresolved_orders?: number | null;
  unknown_orders?: number | null; failed_orders?: number | null; partially_filled_orders?: number | null;
};
export type OperatorStatus = {
  account_activation?:string;
  personal?: {failure?:OrderFailure; request_id:string; request:string; write:string; order:string|null; reason:string|null; detail?:unknown;
    liability:string; phase:string|null; state:string|null; withdraw:boolean; journal_sequence:number|null};
  venue?: string; product?: string; position_count?: number | null;
  positions?: {asset?: string; instrument?: string; quantity: string; side?: string; margin?: string}[] | null;
  id: string; account: string; strategy: string; instrument: string; outcome: string; expires_at: string;
  observed_at_ns: string; revision: string; restored: boolean; stopped: boolean; stop_durable: boolean | null;
  capital_stop_generation?: number | null;
  send_control: string; lease_active: boolean; reducing: boolean; reduction_durable: boolean;
  draining: boolean; exit_supported: boolean; handoff_protection?: boolean; exit_phase: string; attempts: number;
  additional_book?: boolean; continuous?: boolean; contract?: string; account_matched?: boolean; retirement_verified?: boolean; economic_sequence?: string;
  reduce_only_ready?: boolean; close_and_stop_ready?: boolean; group_exit_ready?: boolean;
  unsettled?: boolean | null;
  ticket_wait?: string | null;
  orders: OperatorOrder[] | null; truncated: boolean; orders_state: string | null; economic_state: string | null;
  order_scope?: "ACTIVE_AND_SELECTED" | "SELECTED_ORDER"; execution_metrics?: ExecutionMetrics | null;
  unknown_count: number | null; durable_prefix: string; journal_blocked: boolean;
  balances: {asset: string; free: string; reserved: string; settlement_due?: string}[] | null;
};
export type OperatorReceipt = DeskReview & {
  initial_funding?: boolean;
  id: string; strategy: string; receipt: string; submitted: number;
  order_binding?: { lane_id: string; contract_id: string; generation: number; grant_id: string; grant_generation: number };
  account?: string; contract_id?: string; allocation_id?: string; kind?: string;
  venue?: string; product?: string; instrument?: string; market?: string; outcome?: string; expires_at?: string;
};
export function submittedContracts() {
  return invoke<OperatorReceipt[]>("manual_live_contract", { request: null }).catch(e => { throw normalise(e); });
}
export function ticketMarket(market_id:string,asset_id="") {
  return invoke<{market:Record<string,unknown>;asset_id?:string;fee_bps?:string;tick_size?:string;asks?:string;bids?:string}>(
    "manual_live_contract",{request:{operation:"PUBLIC_TICKET_MARKET",market_id,asset_id}}).catch(e=>{throw normalise(e);});
}
type AssetAmounts = { asset: string; amount: string }[];
export type ContractEconomics = {
  product?: "SPOT" | "PREDICTION_CLAIM" | "PERP";
  perpetual?: { quote: string; margin_added: string; margin_released: string; realized_pnl: string };
  funding?: {
    allocated: number; excluded_book: number; unassigned_account: number;
    received: string; paid: string;
  };
  redemption?: {
    allocated: number; excluded_book: number;
    burned: AssetAmounts; received: AssetAmounts; fees: AssetAmounts; book_reserved: AssetAmounts;
  };
  binding: {
    strategy_id: string; allocation_id: string; contract_id: string; generation: number;
    grant_id: string; grant_generation: number; execution_id: null;
  };
  net_movements: AssetAmounts; remaining_lots: AssetAmounts; fill_fees: AssetAmounts;
  order_reserves: AssetAmounts; book_settlement_due: boolean;
  origin_inventory?: {
    asset: string; quote: string;
    held: string; held_cost: string; held_entry_fee: string;
    elsewhere: string; elsewhere_cost: string; elsewhere_entry_fee: string;
    transferred_out: string; returned: string;
  }[];
  recorded_charges?: AssetAmounts;
  book_settlement_amounts?: AssetAmounts;
};
export type OperatorHistoryPage = {
  contract_economics?: ContractEconomics;
  account?: string; strategy_id?: string; allocation_id?: string; order_binding?: OperatorReceipt["order_binding"];
  id: string; data: Record<string, unknown>[]; offset: number; next_offset: number | null;
  total: number | null; execution_metrics: ExecutionMetrics | null;
  section?: string; source?: string; coverage?: string; journal_stream?: string;
  durable_prefix?: number; durable_digest?: string; observed_at_ns?: string | number;
  strategy_version?: string | null; financial_revision?: number; contract_id?: string;
  order_scope?: "LIVE_CONTRACT" | "LIVE_MANUAL_BOOK" | "LIVE_STRATEGY";
};
export function operatorHistory(id:string, section:string, offset:number) {
  return invoke<OperatorHistoryPage>("manual_live_contract",
    {request:{id,operation:"HISTORY",section,offset:String(offset)}}).catch(e=>{throw normalise(e);});
}
export function contractStages(id: string) {
  return invoke<{id: string; contract: string; stages: Record<string, { status: string }>;
    worker: {worker_ready: boolean; error?: string | null} | null}>(
    "manual_live_contract", { request: { id, operation: "BOOK_STATUS" } }
  ).catch(e => { throw normalise(e); });
}
export type StrategyStopReceipt = {
  schema: "myrmeon-strategy-stop-receipt/1";
  id: string; account: string; strategy: string; contract: string; revision: string;
  command_id: string; received_at_ns: string; durable_ack: true; replayed: boolean;
} & ({ target: "CAPITAL_CONTRACT"; generation: number } | { target: "STRATEGY_TAG"; generation: null });
export function stopStrategy(id: string, revision: string) {
  return invoke<StrategyStopReceipt>("manual_live_contract", {
    request: { id, operation: "STOP_STRATEGY", revision },
  }).catch(e => { throw normalise(e); });
}
export type OperatorAccountStop = {
  schema: "myrmeon-operator-account-stop/1"; id: string; account: string;
  stopped: true; send_control: "PARENT_STOP"; stop_durable: boolean;
};
export function operatorAccountStop(id: string, revision?: string) {
  const request = { id, operation: "EMERGENCY_STOP", ...(revision === undefined ? {} : { revision }) };
  return invoke<OperatorStatus | OperatorAccountStop>("manual_live_contract", { request })
    .catch(e => { throw normalise(e); });
}
export function operatorContract(request: Record<string,string>) {
  if (request.operation === "STOP_STRATEGY") return Promise.reject(new Error("Use stopStrategy for STOP receipts"));
  return invoke<OperatorStatus>("manual_live_contract", { request }).catch(e => { throw normalise(e); });
}
export function listProposals() {
  return invoke<{id:string; received:number}[]>("contract_inbox", {operation:"list"}).catch(e=>{throw normalise(e);});
}
export function readProposal(proposalId:string) {
  return invoke<{principal:string; contract:Record<string,unknown>}>("contract_inbox", {operation:"read",proposalId}).catch(e=>{throw normalise(e);});
}
export function archiveProposal(proposalId:string) {
  return invoke("contract_inbox", {operation:"archive",proposalId}).catch(e=>{throw normalise(e);});
}
export function importStrategyFile(language: string, digest: string) {
  return invoke<{imported:boolean; digest?:string; filename?:string}>("manual_strategy_import", { language, digest }).catch(error => { throw normalise(error); });
}
export function manualLiveReview(intent: Record<string, unknown>, account: string | null, language: "zh" | "en", proposalId?: string) {
  return invoke<ManualLiveReview | InitialFundingRequest>("manual_live_review",
    { intent, account, language, ...(proposalId ? { proposalId } : {}) }).catch(error => { throw normalise(error); });
}
export function manualLiveConfirm(id: string, reviewSha256: string) {
  return invoke<{status: string; execution_id?: string; market_only?: boolean; request_id?: string}>("manual_live_confirm", { id, reviewSha256 }).catch(error => { throw normalise(error); });
}

export * from "./fundingApi";
