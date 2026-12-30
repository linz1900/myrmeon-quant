// Offline Markets > Local instruments with a disposable Chromium profile and synthetic IPC.
import { build } from "vite";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { tmpdir } from "node:os";
import { execFileSync } from "node:child_process";

const browser = process.argv[2];
if (!browser) throw Error("Pass the path to a local Chromium executable.");
const [bundle] = await build({
  root: fileURLToPath(new URL("../", import.meta.url)),
  configFile: false, logLevel: "error", esbuild: { jsx: "automatic" },
  define: { "process.env.NODE_ENV": '"production"' },
  build: { write: false, lib: { entry: "tests/localMarkets.jsx", formats: ["iife"], name: "LocalMarkets" } },
});
const dir = mkdtempSync(join(tmpdir(), "myrmeon-local-markets-"));
try {
  const html = join(dir, "fixture.html");
  writeFileSync(join(dir, "fixture.js"), bundle.output.find(chunk => chunk.isEntry).code);
  writeFileSync(join(dir, "fixture.css"), bundle.output.find(asset => asset.fileName.endsWith(".css")).source);
  writeFileSync(html, '<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="fixture.css">' +
    '<div id="app"></div><output>pending</output><script src="fixture.js"></script>');
  const dom = execFileSync(browser, [
    "--headless", "--no-first-run", "--no-default-browser-check", "--disable-extensions",
    "--disable-background-networking", "--disable-component-update", "--disable-sync",
    "--host-resolver-rules=MAP * ~NOTFOUND", "--disable-gpu", "--user-data-dir=" + join(dir, "profile"),
    "--dump-dom", "--virtual-time-budget=16000", pathToFileURL(html).href,
  ], { encoding: "utf8", timeout: 45000, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  const result = dom.match(/<output>(.*?)<\/output>/s)?.[1];
  if (result !== "PASS") throw Error(result + "\n" + dom.slice(-900));
  console.log("PASS Settings shortcut > Markets > Local instruments, lazy reads, filters, bilingual modes, flags, pinned reload, late replies and no duplicate strategy tab");
  console.log("PASS Market overview, account-scoped grants, source links, imports, capture isolation, field pages, confirmations, changed revisions and ambiguous outcomes");
  console.log("PASS Public feed scope, channel/depth, direct recording, gap/stale, independent recording, capture/import links and duplicate/lost responses");
  console.log("PASS Local data search, independent package and venue, explicit selection, observation, fees, settlement and stale clearance without replay");
} finally {
  rmSync(dir, { recursive: true, maxRetries: 5, retryDelay: 250 });
}
