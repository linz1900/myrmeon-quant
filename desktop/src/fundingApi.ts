import { invoke } from "@tauri-apps/api/core";

export type FundingAction =
  | "authorize" | "renew" | "revoke" | "allocate" | "add" | "split" | "return" | "exit"
  | "profit_policy" | "settle" | "risk_set" | "risk_select" | "contract_check"
  | "paper_recovery" | "paper_activate" | "paper_once";

export type FundingScope = { environment: "live" | "paper"; account_id: string };
export type FundingAllocation = {
  allocation_id: string; strategy_id: string; amount: string; allow_additional_principal?: boolean;
};

export type FundingInput = {
  action: FundingAction;
  allocation_id?: string; strategy_id?: string; task_id?: string;
  amount?: string; other_cash?: string; allow_additional_principal?: boolean;
  allocations?: FundingAllocation[]; allow_rotation?: boolean;
  reinvest_bps?: string; period_ms?: string; scope?: string; metric?: string; value?: string;
  reason?: string; contract_id?: string; execution_id?: string; approval_id?: string;
  grant_id?: string; max_principal?: string; task_limit?: string; expires_at_ms?: string;
  max_reinvest_bps?: string; contract_kind?: string; strategy_ids?: string[];
};

export type FundingRisk = {
  configured?: boolean;
  restricted: boolean | null; latched: boolean | null; fresh: boolean | null;
  daily_loss?: string; drawdown_bps?: number; net_daily_loss?: string; equity?: string;
  revision?: string; valuation_at_ns?: string; current_drawdown_bps?: number;
};

export type FundingBook = {
  allocation_id: string; strategy_id: string; task_id: string;
  principal: string | null; reinvested: string | null; committed: string | null;
  free: string | null; loss: string | null; retained: string | null; profit: string | null;
  returnable: string | null; top_up_limit?: string; other_cash: string | null;
  allowed_actions: FundingAction[]; blocked_reasons: string[];
  profit_high_water?: string; task_limit?: string; task_remaining?: string;
  schedule?: "UNSET" | "MANUAL" | "PERIODIC"; next_due_ms?: number; settlement_sequence?: string;
  risk?: FundingRisk; contract?: string; reinvest_bps?: number; period_ms?: number; revision?: string;
};

export type FundingView = FundingScope & {
  paper_fixed_cap?: string;
  personal?: {
    credential_state: string; service_status: string; connected: boolean | null; sync_ready: boolean | null;
    last_sync_at_ms: number | null; stopped: boolean | null;
    next_step: "CHECK_SETTINGS" | "CHECK_BINDING" | "CHECK_SERVICE" | "CHECK_SYNC" | "CHECK_ACTIVITY";
  };
  revision: string; observed_at_ms: number; stage: string;
  allowed_actions: FundingAction[]; blocked_reasons: string[]; missing_evidence: string[];
  asset: string | null; manual_free: string | null; managed_principal: string | null;
  reserved?: string; settlement_due?: string;
  allocatable: string | null; loss: string | null; in_transit: string | null;
  grant?: {
    grant_id: string; principal_limit?: string; remaining: string | null; expires_at_ms: number;
    max_reinvest_bps: number; revoked: boolean;
  };
  books: FundingBook[]; strategies: string[]; tasks: string[];
  risk?: FundingRisk; operation?: FundingOperation; contracts?: string[]; approvals?: string[];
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
