// Offline React account page, with intercepted Tauri IPC and synthetic rows.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_CORE || "playwright-core");
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const entry = `
  import {createRoot} from "react-dom/client";
  import {QueryClient, QueryClientProvider} from "@tanstack/react-query";
  import {AccountActivity} from "./src/pages/lane/OrderActivity";
  const root = createRoot(document.getElementById("root"));
  const terms={venue:"polymarket",product:"PREDICTION_CLAIM",instrument:"outcome",
    order_type:"GTC",quantity_kind:"SHARES",deadline_ns:"1900000000123456789",wait_policy:"UNTIL_DEADLINE"};
  const waiting={state:"WAITING",available_actions:["WITHDRAW"],write:"NOT_STARTED",reason:"EXECUTION_BOOK_SOURCE_PENDING"};
  const requests=[
    {...waiting,request_id:"ticket-B",original_terms:{...terms,side:"BUY",price:"0.5",quantity:"10"}},
    {...waiting,request_id:"ticket-A",original_terms:{...terms,side:"SELL",price:"0.4321",quantity:"6.001"}},
    {state:"REJECTED",request_id:"old",reason:"RESTART_REVIEW_REQUIRED"},
    {state:"REJECTED",request_id:"budget",original_terms:{...terms,side:"BUY",price:"0.5",
      order_type:"FAK",quantity_kind:"TOTAL_PUSD",quantity:"5.500001",wait_policy:"NO_WAIT"}}
  ];
  window.writes=[];
  window.__TAURI_INTERNALS__={invoke: async (name, args)=>{
    if(name==="personal_activity")return structuredClone({account:"demo",scope:{account:"demo",instrument:"WRONG"},
       unverified:[],complete:true,requests,orders:[]});
    window.writes.push([name,args]);
    if(name!=="manual_live_contract")throw Error(name);
    const row=requests.find(r=>r.request_id===args.request.request_id);
    Object.assign(row,{state:"WITHDRAWN",reason:"WITHDRAWN_BEFORE_DISPATCH",write:"PROVEN_NOT_SENT",available_actions:[]});
    requests.reverse();
    return {};
  }};
  window.show=language=>root.render(<QueryClientProvider key={language} client={new QueryClient()}>
    <AccountActivity account="demo" scope={["demo"]} language={language}/>
  </QueryClientProvider>);
  show("zh");
`;
const bundle = esbuild.buildSync({
  stdin: {contents:entry,loader:"tsx",resolveDir:fileURLToPath(new URL("../", import.meta.url))},
  write:false,bundle:true,jsx:"automatic",define:{"process.env.NODE_ENV":'"production"'}
});
const browser = await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_PATH});
try {
  const page = await browser.newPage({offline:true});
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on("pageerror", e=>errors.push(String(e)));
  await page.setContent('<div id="root"></div>');
  await page.addScriptTag({content:bundle.outputFiles[0].text});
  const ticket = id=>page.locator("article").filter({hasText:id});
  const summary = id=>ticket(id).locator(".order-line").textContent();
  const a = await summary("ticket-A");
  for (const text of ["outcome","卖出 @ 0.4321","GTC","数量 6.001 份","发送截止","UTC","就绪后可自动发送"])
    assert.ok(a.includes(text),a);
  assert.match(await summary("ticket-B"), /买入 @ 0.5.*数量 10 份/);
  assert.match(await summary("budget"), /原始预算 5.500001 pUSD/);
  assert.match(await summary("old"), /原交易条款不可用.*服务已重启/);
  assert.doesNotMatch(await summary("old"), /outcome|WRONG|@/);
  await ticket("ticket-A").getByRole("button",{name:"撤回请求",exact:true}).click();
  await ticket("ticket-A").locator('[data-state="WITHDRAWN"]').waitFor();
  assert.equal(await page.getByRole("button",{name:"撤回请求",exact:true}).count(),1);
  await page.evaluate(()=>window.show("en"));
  await ticket("ticket-B").getByRole("button",{name:"Withdraw request",exact:true}).waitFor();
  assert.match(await summary("ticket-B"), /buy @ 0.5.*Quantity 10 shares.*May send automatically/);
  assert.match(await summary("ticket-A"), /sell @ 0.4321.*Quantity 6.001 shares.*withdrawn/);
  assert.deepEqual(await page.evaluate(()=>window.writes), [
    ["manual_live_contract",{request:{account:"demo",request_id:"ticket-A",operation:"WITHDRAW"}}]
  ]);
  assert.deepEqual(errors,[]);
  console.log("PASS offline account page displays original terms and targets only the selected waiting request");
} finally {
  await browser.close();
}
