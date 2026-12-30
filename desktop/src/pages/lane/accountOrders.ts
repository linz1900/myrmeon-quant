import type { OperatorReceipt, OperatorStatus, PersonalActivity } from "../../api";

type Row = Record<string, unknown>;
export type ActivityCursor = Pick<PersonalActivity, "revision" | "scope" | "next_cursor">;
export type OrderContract = {
  account: string;
  lane: string;
  order: string;
  strategy: string;
  contract: string;
  allocation: string;
  generation: number;
  grant: string;
  grantGeneration: number;
  instrument: string;
};

const key = (value: unknown): value is string =>
  typeof value === "string" && value.trim() === value && value.length > 0;
const generation = (n: unknown): n is number => typeof n === "number" && Number.isSafeInteger(n) && n > 0;
const external = (row: Row) => row.attribution === "EXTERNAL" || row.origin === "EXTERNAL";
const marked = (row: Row) => external(row) || row.attribution === "UNASSIGNED" || row.origin === "UNASSIGNED";
const strategy = (row: Row) => key(row._strategy_id) && row._strategy_id !== "desk-tickets"
  && !marked(row) && row._request_id == null ? row._strategy_id : undefined;

// Only the native admission record can select a contract. Neither the active
// book nor a receipt with a matching strategy name can supply missing fields.
function contractFor(page: PersonalActivity, row: Row, name: string): OrderContract | undefined {
  const owner = row._capital_owner as Row | undefined;
  const scope = page.scope;
  if (!owner || !key(row.id) || !/^[a-f0-9]{64}$/.test(row.id) || !key(row.instrument) ||
      !scope || scope.account !== page.account || !key(scope.lane_id) || !key(scope.writer_instance_id) ||
      owner.strategy_id !== name || owner.execution_id !== null || !key(owner.contract_id) ||
      !key(owner.allocation_id) || !key(owner.grant_id) ||
      !generation(owner.generation) || !generation(owner.grant_generation)) return;
  return { account: page.account, lane: scope.lane_id, order: row.id, strategy: name,
    contract: owner.contract_id, allocation: owner.allocation_id, generation: owner.generation,
    grant: owner.grant_id, grantGeneration: owner.grant_generation, instrument: row.instrument };
}

export function matchesOrderBinding(target: OrderContract, b: OperatorReceipt["order_binding"]) {
  return b?.lane_id === target.lane && b.contract_id === target.contract && b.generation === target.generation &&
    b.grant_id === target.grant && b.grant_generation === target.grantGeneration;
}

export function orderReceipt(target: OrderContract, receipts: OperatorReceipt[]) {
  const matches = receipts.filter(r => r.account === target.account && r.strategy === target.strategy &&
    r.kind === "CONTINUOUS" && r.receipt === "CONTRACT_COMMITTED" && /^[a-f0-9]{32}$/.test(r.id) &&
    r.allocation_id === target.allocation && matchesOrderBinding(target, r.order_binding));
  return matches.length === 1 ? matches[0] : undefined;
}

export function orderStatusMatches(target: OrderContract, id: string, status: OperatorStatus) {
  const selected = status.orders?.filter(o => o.id === target.order);
  return status.id === id && status.account === target.account && status.strategy === target.strategy &&
    status.contract === target.contract && status.additional_book === true && status.continuous === true &&
    status.restored === true && (status.order_scope === "SELECTED_ORDER" ? status.capital_stop_generation === null :
      status.order_scope === "ACTIVE_AND_SELECTED" && status.capital_stop_generation === target.generation) &&
    selected?.length === 1 && selected[0].instrument === target.instrument;
}

function counts(values: unknown[]) {
  const map = new Map<string, number>();
  for (const value of values) if (key(value)) map.set(value, (map.get(value) ?? 0) + 1);
  return map;
}

// Requests and strategy orders share one native cursor. A missing request key
// is never a map key, and an ambiguous join cannot inherit a cancel action.
export function activitySnapshot(page: PersonalActivity | undefined, account: string | null, origin?: ActivityCursor) {
  const scopeKeys = ["account", "environment", "venue", "product", "instrument", "risk_domain", "mode", "writer_instance_id", "lane_id"];
  const changed = !!page && (page.reason === "REVISION_CHANGED" || page.account !== account ||
    (page.scope != null && page.scope.account !== account) ||
    !!origin && (!origin.revision || !origin.scope?.writer_instance_id || page.revision !== origin.revision ||
      scopeKeys.some(k => page.scope?.[k] !== origin.scope?.[k])));
  const last = changed ? undefined : page;
  const requests = last?.requests ?? [];
  const unverified = new Set(last?.unverified);
  const all = last?.orders ?? [];
  const orderCounts = counts(all.map(o => o.id));
  const requestCounts = counts(requests.map(r => r.request_id));
  const claims = counts(requests.map(r => r.order_id));
  const links = counts(all.map(o => o._request_id));
  const seen = new Set<string>();
  const seenRequests = new Set<string>();
  const linked = new Set<Row>();
  const byRequest = new Map(all.filter(row => key(row._request_id)).map(row => [row._request_id, row]));
  const orders: Row[] = [];
  let partial = !!last && !last.complete && last.reason !== "MORE_REQUESTS";
  for (const request of requests) {
    const id = request.request_id;
    if (!key(id) || seenRequests.has(id)) { partial = true; continue; }
    seenRequests.add(id);
    const candidate = byRequest.get(id);
    const verified = requestCounts.get(id) === 1 && (!candidate ? !request.order_id :
      key(candidate.id) && orderCounts.get(candidate.id) === 1 && links.get(id) === 1 &&
      !marked(candidate) && candidate._strategy_id == null && candidate._capital_owner == null &&
      request.order_id === candidate.id && claims.get(candidate.id) === 1);
    const order = verified ? candidate : undefined;
    if (order) linked.add(order);
    if (!verified || request.state === "UNKNOWN" || request.phase === "RECONCILIATION") unverified.add(id);
    orders.push({ ...order, _request: request, _source: "manual", _target: undefined,
      state: unverified.has(id) ? "UNKNOWN" : order?.state ?? request.state,
      liability: order?.liability ?? request.liability,
      cancelable: !unverified.has(id) && order?.cancelable === true && request.state === order.state &&
        Array.isArray(request.available_actions) && request.available_actions.includes("CANCEL") });
  }
  for (const row of all) {
    if (linked.has(row) || key(row.id) && seen.has(row.id)) continue;
    if (key(row.id)) seen.add(row.id);
    const unique = key(row.id) && orderCounts.get(row.id) === 1 && !claims.has(row.id);
    const name = unique ? strategy(row) : undefined;
    const owner = row._capital_owner as Row | undefined;
    const attributed = name && (!owner || owner.strategy_id === name);
    const item = name && attributed && last ? { ...row, _source: "strategy", _request: undefined,
          _target: contractFor(last, row, name), cancelable: false }
      : { ...row, _source: external(row) ? "external" : "unassigned", _target: undefined, _request: undefined,
          _request_id: undefined, cancelable: false, state: "UNKNOWN" };
    if (!attributed) partial = true;
    const rank = row._activity_rank;
    if (typeof rank === "number" && Number.isSafeInteger(rank) && rank >= 0) orders.splice(rank, 0, item);
    else orders.push(item);
  }
  return { changed, requests, orders, unverified, partial: partial || unverified.size > 0, last };
}
