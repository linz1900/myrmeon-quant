// Run from desktop with a local Chromium executable. No native bridge or user profile.
import { build } from "vite";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve, dirname } from "node:path";
import { pathToFileURL } from "node:url";
import { tmpdir } from "node:os";
import { execFileSync } from "node:child_process";

const browser = process.argv[2];
if (!browser) throw Error("Pass the path to a Chromium executable.");
const [bundle] = await build({
  logLevel: "error",
  define: { "process.env.NODE_ENV": '"production"' },
  build: { write: false, lib: { entry: "tests/reportView.jsx", formats: ["iife"], name: "ReportView" } },
});
const script = bundle.output.find(chunk => chunk.isEntry).code;
const base = resolve(tmpdir());
const dir = mkdtempSync(join(base, "myrmeon-report-view-"));
try {
  const html = join(dir, "fixture.html");
  writeFileSync(join(dir, "fixture.js"), script);
  writeFileSync(html, '<!doctype html><meta charset="utf-8"><div id="app"></div><output>pending</output><script src="fixture.js"></script>');
  const dom = execFileSync(browser, [
    "--headless", "--no-first-run", "--no-default-browser-check", "--disable-extensions",
    "--disable-background-networking", "--disable-component-update", "--disable-sync",
    "--host-resolver-rules=MAP * ~NOTFOUND", "--disable-gpu", "--user-data-dir=" + join(dir, "profile"),
    "--dump-dom", "--virtual-time-budget=24000", pathToFileURL(html).href,
  ], { encoding: "utf8", timeout: 45000, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  const result = dom.match(/<output>(.*?)<\/output>/s)?.[1];
  if (result !== "PASS") throw Error((result ?? "no output") + "\n" + dom.slice(-1000));
  console.log("PASS strategy registration, report dependencies, revisions, page recovery and refresh visibility");
} finally {
  if (dirname(resolve(dir)) === base) rmSync(dir, { recursive: true, maxRetries: 5, retryDelay: 250 });
}
