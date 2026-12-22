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

export type CaptureHistory = {
  capture_id: string;
  raw_session: string;
  content_sha256: string;
  records: number;
  channels: Record<string, number>;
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

export async function capturesList(): Promise<{ captures: CaptureSummary[]; warnings: string[] }> {
  try {
    return (await invoke("captures_list")) as { captures: CaptureSummary[]; warnings: string[] };
  } catch (error) {
    throw normalise(error);
  }
}

export async function captureHistory(
  key: string,
  stepMs: number | null,
  channel: "INDIVIDUAL_TRADE" | "TRADE" = "INDIVIDUAL_TRADE",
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
  state: "PENDING" | "UNKNOWN" | "ACCEPTED" | "REJECTED";
  task_id: string | null;
  error: string | null;
  detail: string | null;
  created_at_ns: number;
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

export async function submitExample(submit: Record<string, unknown>): Promise<OutboxRecord> {
  try {
    return (await invoke("research_submit", { submit })) as OutboxRecord;
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchActivity(commandId: string): Promise<OutboxRecord> {
  try {
    return (await invoke("research_activity", { commandId })) as OutboxRecord;
  } catch (error) {
    throw normalise(error);
  }
}

export async function researchPending(): Promise<{ pending: OutboxRecord[] }> {
  try {
    return (await invoke("research_pending")) as { pending: OutboxRecord[] };
  } catch (error) {
    throw normalise(error);
  }
}

export type DatasetRow = {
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

export async function researchDatasets(): Promise<{ datasets: DatasetRow[] }> {
  try {
    return (await invoke("research_datasets")) as { datasets: DatasetRow[] };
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

export async function accountsRefresh(account: string): Promise<{ ok: boolean; account: string; error?: string; detail?: string }> {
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

export type PersonalAccountStatus = {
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
  last_sync_at_ns: string | number | null;
  service_control: {
    send_control: string | null;
    stopped: boolean | null;
    gateway_stopped: boolean | null;
    restore_epoch: number | null;
    restore_reason: string | null;
    journal_durable: number | null;
    writer_instance_id?: string | null;
  } | null;
  ticket_defaults?: {
    venue: string; product: string; base: string | null; quote: string | null; instrument: string | null;
    spot_pair_scope?: boolean; spot_pair_review?: boolean; max_account_position_notional?: string | null;
    capital: string | null; max_order: string | null; max_position_notional: string | null;
    min_order_notional: string | null; max_in_flight_notional: string | null;
    max_open_orders: number | null; price_band_bps: number | null;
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

export type PersonalActivity = {
  schema: string;
  account: string;
  orders: Record<string, unknown>[];
  requests: {
    receipt_id?: string; request_id: string; state: string; reason?: string | null;
    write?: string; liability?: string; _snapshot_revision?: string; available_actions?: string[];
    phase?: string | null; order_id?: string | null; _activity_ns?: string;
  }[];
  complete: boolean;
  unverified: string[];
  reason?: string | null;
  observed_at_ns: string | number | null;
  revision?: string;
  scope?: Record<string, unknown>;
  next_cursor?: string | null;
};

export async function personalActivity(account: string, cursor: string | null = null, limit = 25): Promise<PersonalActivity> {
  try {
    return (await invoke("personal_activity", { account, cursor, limit })) as PersonalActivity;
  } catch (error) {
    throw normalise(error);
  }
}

export type ReportRow = {
  id: string;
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

export type ReportDetail = { id: string; markdown: string; bytes: number };

export async function researchReports(): Promise<{ root: string; reports: ReportRow[] }> {
  try {
    return (await invoke("research_reports")) as { root: string; reports: ReportRow[] };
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

export async function researchReportExport(id: string): Promise<ReportExport> {
  try {
    return (await invoke("research_report_export", { id })) as ReportExport;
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

export async function researchReportCopy(id: string): Promise<{ copied: boolean }> {
  try {
    return (await invoke("research_report_copy", { id })) as { copied: boolean };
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

type DeskReview = { desk_activation?: boolean };
export type InitialFundingRequest = { funding_required: true; asset: string; available: string | null; summary: string; status: 'FUNDING_REQUIRED' };
export type ManualLiveReview = DeskReview & { funding_required?: false; initial_funding?: boolean; funding_pending?: boolean; market_only?: boolean; account_only?: boolean; id: string; review_sha256: string; summary: string; status: string };
export type OperatorOrder = {
  id: string; revision: string; instrument: string; side: string; order_type: string;
  state: string; price: string; filled: string; quantity: string | null;
  cancel_state: string | null; cancelable: boolean;
  liability?: string; reserved_cash?: string; reserved_qty?: string; reserved_fee?: string; released?: string;
  time_in_force?: string | null; reduce_only?: boolean; position_side?: string | null;
};
export type OperatorStatus = {
  account_activation?:string;
  personal?: {request_id:string; request:string; write:string; order:string|null; reason:string|null; detail?:unknown;
    liability:string; phase:string|null; state:string|null; withdraw:boolean; journal_sequence:number|null};
  venue?: string; product?: string; position_count?: number | null;
  positions?: {asset?: string; instrument?: string; quantity: string; side?: string; margin?: string}[] | null;
  id: string; account: string; strategy: string; instrument: string; outcome: string; expires_at: string;
  observed_at_ns: string; revision: string; restored: boolean; stopped: boolean; stop_durable: boolean | null;
  send_control: string; lease_active: boolean; reducing: boolean; reduction_durable: boolean;
  draining: boolean; exit_supported: boolean; handoff_protection?: boolean; exit_phase: string; attempts: number;
  additional_book?: boolean; continuous?: boolean; contract?: string; account_matched?: boolean; retirement_verified?: boolean; economic_sequence?: string;
  group_exit_ready?: boolean;
  unsettled?: boolean | null;
  ticket_wait?: string | null;
  orders: OperatorOrder[] | null; truncated: boolean; orders_state: string; economic_state: string;
  unknown_count: number; durable_prefix: string; journal_blocked: boolean;
  balances: {asset: string; free: string; reserved: string; settlement_due?: string}[] | null;
};
export type OperatorReceipt = DeskReview & {
  id: string; strategy: string; receipt: string; submitted: number;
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
export function operatorHistory(id:string, section:string, offset:number) {
  return invoke<{id:string; data:Record<string,unknown>[]; next_offset:number|null}>("manual_live_contract",
    {request:{id,operation:"HISTORY",section,offset:String(offset)}}).catch(e=>{throw normalise(e);});
}
export function contractStages(id: string) {
  return invoke<{id: string; contract: string; stages: Record<string, { status: string }>;
    worker: {worker_ready: boolean; error?: string | null} | null}>(
    "manual_live_contract", { request: { id, operation: "BOOK_STATUS" } }
  ).catch(e => { throw normalise(e); });
}
export function operatorContract(request: Record<string,string>) {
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
export function manualLiveReview(intent: Record<string, unknown>, account: string | null, language: "zh" | "en") {
  return invoke<ManualLiveReview | InitialFundingRequest>("manual_live_review", { intent, account, language }).catch(error => { throw normalise(error); });
}
export function manualLiveConfirm(id: string, reviewSha256: string) {
  return invoke<{status: string; execution_id?: string; market_only?: boolean; request_id?: string}>("manual_live_confirm", { id, reviewSha256 }).catch(error => { throw normalise(error); });
}

export * from "./fundingApi";
