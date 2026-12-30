// Synthetic HISTORY pages only. No IPC, native runtime or orders.
import assert from "node:assert/strict";
import { orderPage, venueTradeId } from "../src/pages/lane/orderHistory.ts";

const first = {
  id: "receipt", section: "orders", offset: 0, data: [{ state: "FILLED" }], next_offset: 1,
  source: "journal", coverage: "LANE_JOURNAL_STREAM", order_scope: "LIVE_CONTRACT", contract_id: "original",
  durable_prefix: 42, journal_stream: "stream", durable_digest: "a".repeat(64), observed_at_ns: 100,
  total: 2, execution_metrics: { orders: 2, fills: 3, unresolved_orders: 1, unknown_orders: 1,
    failed_orders: 0, partially_filled_orders: null },
};
const start = orderPage(first, first.id, 0);
assert.ok(start.binding);
assert.equal(start.page.data.length, 1);
assert.deepEqual(start.metrics, first.execution_metrics);
const next = { ...first, offset: 1, data: [{ state: "UNKNOWN" }], next_offset: null, observed_at_ns: 200 };
assert.equal(orderPage(next, first.id, 1, start.binding).changed, false);
for (const delta of [{ durable_prefix: 43 }, { durable_digest: "b".repeat(64) }, { journal_stream: "other" },
  { contract_id: "replacement" }, { order_scope: "LIVE_STRATEGY", contract_id: undefined }, { durable_prefix: null }]) {
  assert.equal(orderPage({ ...next, ...delta }, first.id, 1, start.binding).changed, true);
}
assert.throws(() => orderPage(next, first.id, 0), /BINDING/);
assert.throws(() => orderPage(next, "wrong", 1), /BINDING/);
assert.throws(() => orderPage({ ...next, next_offset: 1 }, first.id, 1), /BINDING/);
const empty = orderPage({ ...first, next_offset: null, data: [], total: 0, execution_metrics: { orders: 0 } }, first.id, 0);
assert.equal(empty.metrics.orders, 0);
for (const delta of [{ durable_prefix: null }, { journal_stream: "" }, { durable_digest: "invalid" }, { coverage: null }]) {
  const unverified = orderPage({ ...empty.page, ...delta }, first.id, 0);
  assert.equal(unverified.binding, undefined);
  assert.equal(unverified.metrics, null);
}
const snapshot = orderPage({ id: first.id, data: first.data, offset: 0, next_offset: null, total: null, execution_metrics: null }, first.id, 0);
assert.equal(snapshot.metrics, null);
assert.equal(snapshot.binding, undefined);
assert.equal(snapshot.page.data.length, 1);
console.log("Order history page binding, scope totals and snapshot fallback passed.");

const fillId = native_trade_id => ({stage: "FILL_APPLIED", native_trade_id});
for (const value of ["0", "701", "9007199254740993", "18446744073709551615"]) {
  assert.equal(venueTradeId("binance", fillId(value)), value);
}
for (const value of [null, undefined, 701, "01", "1e2", "-1", "18446744073709551616", "unverified"]) {
  assert.equal(venueTradeId("binance", fillId(value)), undefined);
}
assert.equal(venueTradeId("other", fillId("701")), undefined);
assert.equal(venueTradeId("binance", {...fillId("701"), stage: "ORDER_TERMINAL"}), undefined);
console.log("PASS exact optional venue trade IDs");
