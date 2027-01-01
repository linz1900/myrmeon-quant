// Read-only native STATUS snapshots. No browser, account or IPC.
import assert from "node:assert/strict";
import { contractActionReady } from "../src/pages/lane/strategyStop.ts";

const row = {additional_book:true, stopped:false, restored:true, reducing:false, draining:false,
  lease_active:true, exit_supported:true, reduce_only_ready:true, close_and_stop_ready:true};
const reduce = delta => contractActionReady({...row, ...delta}, "REDUCE_ONLY");
const exit = delta => contractActionReady({...row, ...delta}, "CLOSE_AND_STOP");
assert.ok(reduce({}) && exit({}));
assert.ok(!reduce({reducing:true}) && exit({reducing:true}));
assert.ok(!exit({lease_active:false}) && !exit({exit_supported:false}));
for (const delta of [{stopped:true}, {restored:false}, {draining:true}, {order_scope:"SELECTED_ORDER"}]) {
  assert.ok(!reduce(delta) && !exit(delta));
}
for (const value of [false, null, 1, "true"]) {
  assert.ok(!reduce({reduce_only_ready:value}) && !exit({close_and_stop_ready:value}));
}
assert.ok(!reduce({reduce_only_ready:undefined}));
assert.ok(reduce({reduce_only_ready:undefined, additional_book:false}));
assert.ok(exit({close_and_stop_ready:undefined}));
console.log("PASS contract controls, native readiness, historical order and legacy snapshot boundaries");
