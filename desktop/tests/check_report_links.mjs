// Cursor replay only. No renderer, IPC or persisted state.
import assert from "node:assert/strict";
import { linkLimit, reportLinkPage } from "../src/pages/research/reportLinkPage.ts";

assert.equal(linkLimit, 25);
const stamp = "1700000000000000123";
const rows = Array.from({length: 51}, (_, i) => ({
  created_at_ns: stamp, experiment_id: "exp-" + String(51 - i).padStart(64, "0"),
}));
const signal = new AbortController().signal;
function reader(items) {
  return async before => {
    if (before) assert.equal(before.created_at_ns, stamp);
    const rest = items.filter(row => !before || row.experiment_id < before.id);
    const experiments = rest.slice(0, linkLimit);
    return {experiments, before: rest.length > linkLimit
      ? {created_at_ns: stamp, id: experiments.at(-1).experiment_id} : null};
  };
}

function check(page, items, start, range) {
  assert.deepEqual(page.experiments, items.slice(start, start + linkLimit));
  assert.equal(page.range, range);
  assert.equal(page.previous !== null, start > 0);
  assert.equal(page.next !== null, items.length > start + linkLimit);
}
const read = reader(rows);
const first = await reportLinkPage(0, signal, read);
check(first, rows, 0, "1–25");
const second = await reportLinkPage(first.next.length, signal, read);
check(second, rows, 25, "26–50");
const third = await reportLinkPage(second.next.length, signal, read);
check(third, rows, 50, "51–51");
const back = await reportLinkPage(third.previous.length, signal, read);
assert.deepEqual(back, second);
assert.deepEqual(await reportLinkPage(back.next.length, signal, read), third);

const other = rows.slice(4, 6);
check(await reportLinkPage(0, signal, reader(other)), other, 0, "1–2");
const changed = [{created_at_ns: stamp, experiment_id: "exp-" + "f".repeat(64)}, ...rows];
check(await reportLinkPage(2, signal, reader(changed)), changed, 50, "51–52");
changed.splice(4, 2);
const shorter = await reportLinkPage(2, signal, reader(changed));
check(shorter, changed, 25, "26–50");
assert.equal(shorter.pages.length, 1);
check(await reportLinkPage(2, signal, reader(other)), other, 0, "1–2");
check(await reportLinkPage(2, signal, reader([])), [], 0, "");

// A tail can also disappear after the preceding read advertised another page.
const race = await reportLinkPage(2, signal, before =>
  before?.id === rows[49].experiment_id ? reader([])(before) : read(before));
check(race, rows.slice(0, 50), 25, "26–50");
const controller = new AbortController();
let calls = 0;
await assert.rejects(reportLinkPage(2, controller.signal, async before => {
  ++calls;
  controller.abort();
  return read(before);
}), {name: "AbortError"});
assert.equal(calls, 1);
console.log("Report link cursor replay passed");
