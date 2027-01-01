import { invoke } from "@tauri-apps/api/core";
import type { AccountCash } from "./api";

export type FundingAction =
  | "authorize" | "renew" | "revoke" | "allocate" | "add" | "split" | "return" | "exit" | "exit_position"
  | "risk_set" | "risk_disable" | "risk_resume" | "risk_select" | "contract_check"
  | "paper_recovery" | "paper_activate" | "paper_once";

export type FundingScope = { environment: "live" | "paper"; account_id: string };
export type FundingAllocation = {
  allocation_id: string; strategy_id: string; amount: string; allow_additional_principal?: boolean;
};
type GrantTerm = string | {mode: "OFF"};

export type FundingInput = {
  action: FundingAction;
  allocation_id?: string; strategy_id?: string; task_id?: string;
  quantity?: string; asset?: string; instrument?: string; financial_revision?: string;
  amount?: string; allow_additional_principal?: boolean;
  allocations?: FundingAllocation[]; allow_rotation?: boolean;
  scope?: string; metric?: string; value?: string;
  reason?: string; contract_id?: string; execution_id?: string; approval_id?: string;
  grant_id?: string; max_principal?: GrantTerm; max_cumulative_notional?: string; task_limit?: string; task_limits?: Record<string,string>; expires_at_ms?: GrantTerm;
  contract_kind?: string; strategy_ids?: string[];
};

export type FundingRisk = {
  configured?: boolean; day_return_bps?: number | null;
  restricted: boolean | null; latched: boolean | null; fresh: boolean | null;
  daily_loss?: string; drawdown_bps?: number; net_daily_loss?: string; equity?: string;
  revision?: string; valuation_at_ns?: string; current_drawdown_bps?: number;
};

export type FundingBook = {
  allocation_id: string; strategy_id: string; task_id: string;
  account_task_v1?: string;
  principal: string | null; net_inflow: string | null; deployed: string | null; committed: string | null;
  initial_principal?: string | null; quote_realized_net?: string | null; unrealized_profit?: string | null;
  free: string | null; loss: string | null; trading_limit: string | null; profit: string | null;
  exit_position?: { instrument: string; asset: string; available: string; financial_revision: string };
  returnable: string | null; top_up_limit?: string; surplus: string | null;
  allowed_actions: FundingAction[]; blocked_reasons: string[];
  task_limit?: string; task_remaining?: string;
  risk?: FundingRisk; contract?: string; allow_additional_principal?: boolean; revision?: string;
};

type ObservedAsset = {
  asset: string; available: string | null; locked: string | null;
  total: string | null; external_hold: string | null; external_fee_bound?: string | null;
};
export type AccountSnapshot = ObservedAsset & {
  source: "ACCOUNT_WATCH"; observed_at_ms: number | null;
  external_count: number | null; open_orders: number | null; settlement_pending: boolean | null;
  other_assets: ObservedAsset[] | null;
};
export type FundingView = FundingScope & {
  paper_fixed_cap?: string;
  account_available?: string | null; account_available_until_ms?: number | null; account_cash?: AccountCash;
  personal?: {
    product?: string; account_snapshot?: AccountSnapshot;
    database_issue?: string | null;
    credential_state: string; service_status: string; connected: boolean | null; sync_ready: boolean | null;
    last_sync_at_ms: number | null; stopped: boolean | null;
    next_step: "REINITIALIZE_REQUIRED" | "CHECK_SETTINGS" | "CHECK_BINDING" | "CHECK_SERVICE" | "CHECK_SYNC" | "CHECK_ACTIVITY";
  };
  revision: string; observed_at_ms: number; stage: string;
  allowed_actions: FundingAction[]; blocked_reasons: string[]; missing_evidence: string[];
  asset: string | null; account_limit?: string; manual_free: string | null; managed_principal: string | null;
  reserved?: string; settlement_due?: string;
  allocatable: string | null; loss: string | null; in_transit: string | null;
  grant_switches_available?: boolean;
  grant?: {
    grant_id: string; grant_generation?: string; principal_limit?: string; remaining?: string | null; expires_at_ms?: number;
    principal_limit_disabled?: boolean; deadline_disabled?: boolean; extension_available?: boolean;
    revoked: boolean; expired?: boolean; instruments?: string[];
    committed?: string | null; shared_budget?: boolean;
    groups?: Record<string, {strategies: string[]; targets?: string[]; max_principal: string; committed?: string | null;
      max_cumulative_notional?: string; allow_rotation: boolean; allow_additional_principal: boolean}>;
  };
  allocation_targets?: Record<string,string>;
  aggregate_allocatable?: string;
  allocatable_by_task?: Record<string,string>;
  books: FundingBook[]; strategies: string[]; tasks: string[];
  risk?: FundingRisk; manual_risk?: FundingRisk; operation?: FundingOperation; contracts?: string[]; approvals?: string[];
};

export type FundingReview = {
  review_id: string; digest: string; expires_at_ms: number; action: FundingAction;
  changes: Record<string, string>; warnings: string[];
};

export type FundingOperation = {
  operation_id: string; action: FundingAction; stage: string; command_ids: string[];
  message?: string; steps?: Array<{command_id: string; stage: string}>;
};

// Select only the two scope fields even when a caller passes a full FundingView.
export function fundingView({environment, account_id}: FundingScope, operation_id?: string) {
  const request = operation_id === undefined ? {environment, account_id} : {environment, account_id, operation_id};
  return invoke<FundingView>("funding_view", {request});
}

export function fundingPreview({environment, account_id}: FundingScope, input: FundingInput) {
  return invoke<FundingReview>("funding_preview", {request: {environment, account_id, input}});
}

export function fundingConfirm({environment, account_id}: FundingScope, review_id: string, digest: string) {
  return invoke<FundingOperation>("funding_confirm", {request: {environment, account_id, review_id, digest}});
}

export function fundingStatus({environment, account_id}: FundingScope, operation_id?: string) {
  const request = operation_id === undefined ? {environment, account_id} : {environment, account_id, operation_id};
  return invoke<FundingOperation | null>("funding_status", {request});
}
