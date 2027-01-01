import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
const require = createRequire(import.meta.url);
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const { outputFiles } = esbuild.buildSync({
  stdin: { contents: `
    import { renderToStaticMarkup } from "react-dom/server";
    import { Orders } from "./src/pages/lane/OrderActivity";
    import { activitySnapshot } from "./src/pages/lane/accountOrders";
    export function render(page, language) {
      const rows = page.orders ? activitySnapshot(page, page.account).orders : page.data;
      return renderToStaticMarkup(<Orders account={page.account} rows={rows} language={language}/>);
    }
  `, loader: "tsx", resolveDir: fileURLToPath(new URL("../", import.meta.url)) },
  write: false, bundle: true, jsx: "automatic", platform: "node", format: "cjs",
  define: { "process.env.NODE_ENV": '"production"' },
});
const mod = { exports: {} };
new Function("module","require",outputFiles[0].text)(mod, require);
const { render } = mod.exports;
const page = JSON.parse(readFileSync(0, "utf8"));
for (const [lang, label, filled] of [["en","Original budget ","Filled "],["zh","原始预算 ","已成交 "]]) {
  const html = render(page, lang);
  assert.equal(html.split(label+"10.123456 pUSD").length, 3);
  assert.ok(!html.includes(" / —"));
  for (const row of page.orders) {
    assert.ok(html.includes(filled+row.filled+"<small>"));
    const history = {...row, qty:"0", budget_asset:undefined};
    assert.ok(render({data:[history]}, lang).includes(label+"10.123456 pUSD"));
  }
  const spot = {id:"spot", filled_qty:"1", quote_budget:{total:"15",max_principal:"14"}, budget_asset:"USDT"};
  assert.ok(render({data:[spot]}, lang).includes(label+"15 USDT"));
  const quant = render({data:[{id:"qty",filled_qty:"1",qty:"7",reserved_cash:"10"}]}, lang);
  assert.ok(quant.includes(filled+"1 / 7") && !quant.includes(label));
}
console.log("PASS: desktop activity and history show original budgets with units and preserve quantity orders");
