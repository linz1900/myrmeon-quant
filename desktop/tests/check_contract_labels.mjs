// Synthetic display data only. No renderer, runtime or IPC.
import assert from "node:assert/strict";
import { contractReference, installationLabel, instanceLabels } from "../src/pages/lane/contractLabels.ts";

import { buildMonitorItems } from "../src/pages/lane/strategyMonitor.ts";

const book = { contract: "replacement", strategy_id: "Morning", allocation_id: "shared" };
const old = { id: "old", strategy: "Morning", account: "owner", allocation_id: "shared", contract_id: "original", submitted: 1 };
const current = { ...old, id: "new", contract_id: "replacement", submitted: 2 };
const missing = { ...old, id: "missing", contract_id: undefined, submitted: 3 };
const other = { ...old, id: "other", account: "another" };
const rowsFor = receipts => buildMonitorItems("owner", receipts, [book]);
const pending = rowsFor([old, other, missing]);
assert.equal(pending[0].current, undefined);
assert.deepEqual(pending.map(contractReference), ["replacement", "original", undefined]);
assert.deepEqual(pending.slice(1).map(row => row.current.id), ["old", "missing"]);
assert.deepEqual(rowsFor([old, current]).map(row => row.current.id), ["new", "old"]);
assert.equal(rowsFor([{ ...current, allocation_id: "different" }])[0].current, undefined);
assert.equal(contractReference({ book, current: old }), "replacement");
assert.equal(contractReference({ book }), "replacement");
assert.equal(contractReference({}), undefined);

const installation = { strategy_id: "Morning", strategy_version: "1", stage: "ACTIVE" };
const rows = [
  { ...installation, install_id: "b" },
  { ...installation, install_id: "a" },
  { ...installation, install_id: "c", strategy_version: "2" },
];
const labels = (items, zh) => instanceLabels(items, row => row.install_id, installationLabel, zh);
assert.equal(installationLabel(rows[0]), "Morning · 1 · ACTIVE");
assert.deepEqual([...labels(rows, false)], [["a", "Instance 1"], ["b", "Instance 2"]]);
assert.deepEqual(labels([...rows].reverse(), false), labels(rows, false));
assert.equal(labels(rows, true).get("b"), "实例 2");
assert.deepEqual(rows.map(row => row.install_id), ["b", "a", "c"]);
console.log("Contract reference and duplicate installation labels passed.");
