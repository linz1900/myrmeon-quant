// @ts-nocheck
import "../../desktop/src/styles.css";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { ManualLive } from "../../desktop/src/pages/lane/ManualLive";
import { ContractManagement } from "../../desktop/src/pages/lane/ContractManagement";
import { selectPersonalAccount } from "../../desktop/src/personalAccounts";

const unlimited = "999999999999999999.99999999";
const account = (id, venue = "binance", product = "SPOT") => ({
  account_id: id, alias: id, venue, product, environment: "LIVE", credential_revision: 1,
  service_status: "available", allowed_actions: [], trading_authorized: true,
  ticket_defaults: {
    venue, product, base: id === "ETH" || id === "BTC" ? id : "ETH", quote: "USDT",
    instrument: (id === "ETH" || id === "BTC" ? id : "ETH") + "USDT", capital: unlimited, max_order: unlimited,
    max_position_notional: "500", fee_upper_bps: 10, claims: [],
    sources: { max_position_notional: "EXPLICIT", max_order_notional: "DEFAULT", capital: "DEFAULT" },
  },
});
const emptyView = id => ({
  environment: "live", account_id: id, revision: "1", observed_at_ms: Date.now(),
  stage: "READY", allowed_actions: [], blocked_reasons: [], missing_evidence: [], asset: "USDC",
  manual_free: "100", managed_principal: "0", allocatable: "100", loss: null, in_transit: null,
  books: [], strategies: [], tasks: [],
});
const state = window.testState = {
  accounts: [account("ETH"), account("BTC"), account("poly", "polymarket", "PREDICTION_CLAIM")],
  selectedAccount: "ETH",
  proposals: {}, proposalRows: [], receipts: [], statuses: {},
  views: { ETH: emptyView("ETH"), BTC: emptyView("BTC"), poly: emptyView("poly") },
  importMode: "success", importFilename: "five_shares.py", importCalls: [],
  reviewResponses: [], confirmResponses: [], holdReview: false, holdConfirm: false,
  mutations: [], reviewCalls: 0, confirmCalls: 0, fundingCalls: [], afterMutation: {},
  holdStatus: false, statusErrors: {},
};
window.testCalls = [];
window.backClicks = 0;
let client;
let sequence = 0;
const root = createRoot(document.getElementById("root"));

function mount(node) {
  client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  root.render(<QueryClientProvider client={client}>{node}</QueryClientProvider>);
}
window.renderManual = (page = "order", language = "en", theme = "dark") => {
  state.language = language;
  document.documentElement.dataset.theme = theme;
  selectPersonalAccount(state.selectedAccount);
  mount(<ManualLive key={++sequence} language={language} initialPage={page} />);
};
window.renderMonitor = (options = {}) => {
  document.documentElement.dataset.theme = options.theme || "dark";
  mount(<ContractManagement key={++sequence} language={options.language || "en"}
    account={options.account === undefined ? "ETH" : options.account}
    accountLabel={options.accountLabel || options.account || "ETH"}
    scopeKey={options.scopeKey || "scope-" + (options.account || "ETH")}
    submitted={options.submitted}
    onBack={() => { window.backClicks++; }} />);
};
window.__TAURI_INTERNALS__ = { invoke: async (name, args = {}) => {
  window.testCalls.push({ name, args: structuredClone(args) });
  if (name === "personal_accounts") return { accounts: structuredClone(state.accounts) };
  if (name === "manual_live_contract") {
    const req = args.request;
    if (req == null) return structuredClone(state.receipts);
    if (req.operation === "STATUS") {
      if (state.holdStatus) return new Promise((resolve, reject) => { state.pendingStatus = { resolve, reject }; });
      if (state.statusErrors[req.id]) throw { code: "STATUS_UNAVAILABLE", detail: state.statusErrors[req.id] };
      const row = state.statuses[req.id];
      if (!row) throw { code: "UNKNOWN_CONTRACT", detail: "No status fixture for " + req.id };
      return structuredClone(row.status || row);
    }
    if (req.operation === "HISTORY") return { id: req.id, data: [], next_offset: null };
    if (req.operation === "BOOK_STATUS") return { id: req.id, contract: "desk", stages: { activate: { status: "DURABLE" } }, worker: { worker_ready: true } };
    if (req.operation === "PUBLIC_TICKET_MARKET") return { market: { id: req.market_id, outcomes: ["Yes", "No"], positionIds: ["1", "2"] } };
    state.mutations.push({ id: req.id, request: structuredClone(req) });
    if (state.afterMutation[req.operation]) return structuredClone(state.afterMutation[req.operation]);
    const row = state.statuses[req.id];
    return structuredClone(row?.status || row || { id: req.id, status: "OK" });
  }
  if (name === "contract_inbox") {
    if (args.operation === "list") return structuredClone(state.proposalRows);
    if (args.operation === "read") {
      const row = state.proposals[args.proposalId];
      if (!row) throw { code: "INVALID_PROPOSAL", detail: "Proposal was archived or is unavailable" };
      return structuredClone(row);
    }
    if (args.operation === "archive") {
      state.proposalRows = state.proposalRows.filter(row => row.id !== args.proposalId);
      delete state.proposals[args.proposalId];
      return { archived: true };
    }
  }
  if (name === "manual_strategy_import") {
    state.importCalls.push({ language: args.language, digest: args.digest });
    if (state.importMode === "cancel") return { imported: false };
    if (state.importMode === "mismatch") throw { code: "VALUEERROR", detail: "Strategy size or SHA-256 differs from the selected contract" };
    if (state.importMode === "failed") throw { code: "OSERROR", detail: "[Errno 13] Permission denied: selected file" };
    if (state.importMode === "hold") return new Promise((resolve, reject) => { state.pendingImport = { resolve, reject }; });
    return { imported: true, digest: args.digest, ...(state.importFilename == null ? {} : { filename: state.importFilename }) };
  }
  if (name === "manual_live_review") {
    state.reviewCalls++;
    if (state.reviewResponses.length) {
      const response = state.reviewResponses.shift();
      if (response.error) throw response.error;
      return structuredClone(response);
    }
    if (state.holdReview) return new Promise((resolve, reject) => { state.pendingReview = { resolve, reject }; });
    return { id: "review-" + state.reviewCalls, review_sha256: "review-sha", summary: "Synthetic review summary", status: "REVIEW_REQUIRED" };
  }
  if (name === "manual_live_confirm") {
    state.confirmCalls++;
    if (state.holdConfirm) return new Promise((resolve, reject) => { state.pendingConfirm = { resolve, reject }; });
    if (state.confirmResponses.length) {
      const response = state.confirmResponses.shift();
      if (response.error) throw response.error;
      return structuredClone(response);
    }
    return { status: "CONTRACT_COMMITTED" };
  }
  if (name === "funding_view") {
    const request = args.request || {};
    state.fundingCalls.push({ account: request.account_id });
    const view = state.views[request.account_id];
    if (!view) throw { code: "FUNDING_ACCOUNT_UNAVAILABLE", detail: "No funding fixture" };
    if (view.__error) throw { code: "FUNDING_UNAVAILABLE", detail: view.__error };
    return structuredClone(view);
  }
  if (name === "personal_activity") return { schema: "personal-activity/1", account: "ETH", orders: [], requests: [], complete: true, unverified: [], observed_at_ns: null };
  if (name === "settings_preferences") return { preferences: { theme: state.theme || "dark" } };
  if (name === "accounts_status") return { accounts: [] };
  if (name === "accounts_observations") return { accounts: {} };
  if (name === "lanes_list") return { lanes: [], root: null, read_only: true };
  return {};
}};
