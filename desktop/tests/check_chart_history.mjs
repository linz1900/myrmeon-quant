// Render the real React chart to SVG in Node. No browser, Tauri process or user data.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "vite";

const entry = resolve("tests/chart-entry.jsx").replaceAll("\\", "/");
const result = await build({
  configFile: false, logLevel: "error", esbuild: { jsx: "automatic" },
  plugins: [{
    name: "chart-fixture",
    resolveId(id) { if (id.replaceAll("\\", "/") === entry) return entry; },
    load(id) {
      if (id !== entry) return;
      return `import {renderToStaticMarkup} from "react-dom/server";
        import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
        import {CaptureHistory} from "../src/pages/capture/CaptureHistory";
        import {CandleChart} from "../src/CandleChart";
        export {captureHistory} from "../src/api";
        export function chart(series, orderMs) {
          return renderToStaticMarkup(<CandleChart language="en" series={series}
            intervalMs={series.interval_ms} orderMs={orderMs} quality={null}/>);
        }
        export function history(data) {
          const client = new QueryClient();
          client.setQueryData(["capture-history", "sample", 60_000, null], data);
          return renderToStaticMarkup(<QueryClientProvider client={client}>
            <CaptureHistory language="en" capture={{key: "sample"}} stepMs={60_000} view="candles"/>
          </QueryClientProvider>);
        }`;
    }
  }],
  build: { ssr: entry, write: false, minify: false, rollupOptions: { output: { format: "cjs" } } }
});
const fixture = {};
new Function("exports", "require", result.output.find(chunk => chunk.isEntry).code)(fixture, createRequire(import.meta.url));

globalThis.window = { __TAURI_INTERNALS__: { invoke: (method, args) => ({method, args}) } };
for (const channel of [undefined, null, "TRADE", "INDIVIDUAL_TRADE"]) {
  const call = await fixture.captureHistory("sample", 60_000, channel);
  assert.deepEqual(call, {method: "captures_history", args: {key: "sample", stepMs: 60_000, channel: channel ?? null}});
}
delete globalThis.window;

const minute = 60_000;
const series = (opens, gaps = []) => ({
  interval_ms: minute, as_of_ms: 61 * minute, gaps,
  candles: opens.map(n => ({opened_ms: n * minute, close_ms: (n + 1) * minute - 1,
    open: "2", close: "2", high: "2", low: "2", volume: "1", order_confirmed: true}))
});
const centers = html => [...html.matchAll(/class="bar"><line x1="([^"]+)"/g)].map(m => Number(m[1]));
const close = (a, b) => assert.ok(Math.abs(a - b) < 1e-8, `${a} != ${b}`);
const adjacent = centers(fixture.chart(series([0, 1, 2])));
for (let i = 0; i < 3; i++) close(adjacent[i], 8 + 898 * (i + 0.5) / 3);
const sparse = fixture.chart(series([0, 1, 60], [[2 * minute, 3 * minute]]), 20 * minute);
const x = centers(sparse);
assert.equal(x.length, 3);
close((x[2] - x[1]) / (x[1] - x[0]), 59);
close(Number(sparse.match(/class="source-gap" x="[^"]+" width="([^"]+)"/)[1]), x[1] - x[0]);
assert.match(sparse, /1970-01-01 00:00:00 UTC/);
assert.match(sparse, /1970-01-01 01:01:00 UTC/);
assert.match(sparse, /Time without bars · 58 min/);
assert.match(sparse, /Source gaps · 1 min/);
assert.match(sparse, /No trade bar at order time/);
const longGap = fixture.chart(series([0, 60], [[minute, 60 * minute]]), 60 * minute);
assert.match(longGap, /Source gaps · 59 min/);
close(Number(longGap.match(/<circle cx="([^"]+)"/)[1]), centers(longGap)[1]);
const blank = fixture.chart(series([0, 60]));
assert.match(blank, /Time without bars · 59 min/);
assert.doesNotMatch(blank, /source-gap|Source gaps/);
const history = fixture.history({chart_channel: "TRADE", channels: {TRADE: 1}, empty_reason: "NO_VISIBLE_TRADES"});
assert.match(history, /<option value="auto" selected/);
assert.match(history, /<option value="INDIVIDUAL_TRADE"/);
assert.match(history, /<option value="TRADE"/);
assert.match(history, /Chart source<\/dt><dd>TRADE/);
assert.match(history, /NO_VISIBLE_TRADES/);
assert.equal(centers(history).length, 0);
console.log("Chart API, channel controls, UTC geometry, source gaps and order markers passed.");
