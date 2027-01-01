// Render the real activity rows offline. The input is a synthetic Service page.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
const require = createRequire(import.meta.url);
const esbuild = createRequire(require.resolve("vite"))("esbuild");
const { outputFiles } = esbuild.buildSync({
  stdin: { contents: `
    import { renderToStaticMarkup } from "react-dom/server";
    import { Orders, OrderRefusal, Decision } from "./src/pages/lane/OrderActivity";
    export function monitor(order, language) {
      return renderToStaticMarkup(<OrderRefusal order={order} language={language}/>);
    }
    export function decision(row, language) {
      return renderToStaticMarkup(<Decision row={row} language={language}/>);
    }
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
const { render, monitor, decision } = mod.exports;
const order = {id:"a".repeat(64), instrument:"A", state:"PROVEN_NOT_SENT", _request_id:"ticket",
  failure:{source:"local",category:"RISK_RESTRICTED"}};
const other = {id:"b".repeat(64), instrument:"B", state:"PROVEN_NOT_SENT", _strategy_id:"Trend",
  failure:{source:"local",category:"RATE_LIMITED"}};
const page = {account:"fixture",complete:true,orders:[order,other],unverified:[],
  requests:[{request_id:"ticket", order_id:order.id, state:order.state}]};
for(const [lang, risk, rate, fallback] of [
  ["zh","发送前未通过风控检查","已达到发送频率上限","原因未确认"],
  ["en","Risk check blocked the order before sending","Order send rate limit reached","Reason unavailable"]
]){
  const articles = render(page, lang).split("</article>");
  assert.ok(articles[0].includes(risk) && !articles[0].includes(rate));
  assert.ok(articles[1].includes(rate) && !articles[1].includes(risk));
  assert.ok(render({data:[order]}, lang).includes(risk));
  assert.ok(!render({...page, unverified:["ticket"]},lang).includes(risk));
  const local = category => ({source:"local",category});
  const tr = (zh,en) => lang === "zh" ? zh : en;
  const service = tr("服务交付网关前","Service before gateway handoff");
  const gateway = tr("网关首次写入前","Gateway before first write");
  const admission = tr("下单审核","Admission");
  const venue = tr("交易所回报","Venue response");
  const deadline = tr("订单在发送前已超时","Order expired before sending");
  const failed = {...order,failure:{...local("DEADLINE_EXPIRED"),stage:"SERVICE_BEFORE_HANDOFF"}};
  const gatewayOrder = {...other,failure:{...local("RATE_LIMITED"),stage:"GATEWAY_BEFORE_WRITE"}};
  const rejection = {request_id:"admission-1",state:"REJECTED",reason:"FEE_LIMIT",write:"PROVEN_NOT_SENT",
    failure:{...local("FEE_LIMIT"),stage:"ADMISSION"}};
  const staged = {...page,orders:[failed,gatewayOrder], requests:[...page.requests,rejection]};
  const rows = render(staged,lang).split("</article>");
  assert.ok(rows[0].includes(service) && rows[0].includes(deadline) && !rows[0].includes(gateway));
  assert.ok(rows[1].includes(admission) && rows[1].includes("admission-1") &&
    rows[1].includes(tr("费率超过委托上限","Fee exceeds the approved cap")));
  assert.ok(rows[2].includes(gateway) && rows[2].includes(rate) && !rows[2].includes(service));
  assert.ok(monitor(failed,lang).includes(tr("委托截止时间和本机时钟","order deadline and local clock")));
  assert.ok(monitor(gatewayOrder,lang).includes(tr("发送频率和排队中的委托","send rate and queued orders")));
  const refused = {...other,venue:"polymarket",state:"REJECTED",
    failure:{source:"polymarket",stage:"VENUE",category:"BALANCE_OR_ALLOWANCE",code:"400"}};
  const html = render({data:[refused]},lang);
  assert.ok(html.includes(venue) && html.includes("HTTP 400") && html.includes(tr("余额或授权额度不足","balance or allowance")));
  assert.ok(monitor(refused,lang).includes(tr("同时核对","Check both")));
  const d = {disposition:{disposition:"REJECTED",code:"RISK_RESTRICTED"},risk_reason:"POSITION_LIMIT"};
  for (const result of [d,{...d,failure:{...local("POSITION_LIMIT"),stage:"ADMISSION"}}]) {
    const node = decision(result,lang);
    assert.ok(node.includes(admission) && node.includes(tr("超过持仓上限","Position limit exceeded")));
  }
  assert.ok(!monitor({...refused,state:"UNKNOWN"},lang));
  assert.ok(!monitor({...refused,venue:"binance"},lang).includes("400"));
  const unknown = render({...staged,unverified:["ticket","admission-1"]},lang);
  assert.ok(!unknown.includes(service) && !unknown.includes(admission) && !unknown.includes(deadline));
  const malformed = {...order,failure:{...failed.failure,category:"private text",code:"private text"}};
  assert.ok(!monitor(malformed,lang).includes("private text") && monitor(malformed,lang).includes(fallback));
  const allowance = local("EXCHANGE_ALLOWANCE_INSUFFICIENT");
  const hint = lang === "zh" ? "交易所授权额度不足，请在钱包中核对该资产的授权"
    : "Exchange allowance is insufficient. Check the asset approval in your wallet.";
  const zero = lang === "zh" ? "发送通道未写入任何订单数据" : "Transport wrote no order data";
  const pair = render({...page,orders:[{...order,failure:allowance},{...other,failure:local("TRANSPORT_ZERO_PREFIX")}]},lang).split("</article>");
  assert.ok(pair[0].includes(hint) && !pair[0].includes(zero));
  assert.ok(pair[1].includes(zero) && !pair[1].includes(hint));
  assert.ok(render({data:[{...other,failure:allowance}]},lang).includes(hint));
  for(const [category, zh, en] of [
    ["ADAPTER_ALLOWANCE_INSUFFICIENT","适配器授权额度不足","Adapter allowance is insufficient"],
    ["ALLOWANCE_POLICY_UNMET","授权额度未满足当前规则","Allowance does not meet the current rules"],
    ["OUTCOME_OPERATOR_NOT_APPROVED","未授权转移结果代币","Outcome token transfers are not approved"],
    ["TRANSPORT_TIMEOUT_BEFORE_PREFIX","写入订单前连接超时","Connection timed out before writing the order"],
  ]){
    const html = render({data:[{...order,failure:local(category)}]},lang);
    assert.ok(html.includes(lang === "zh" ? zh : en) && !html.includes(hint));
  }
  for(const state of ["UNKNOWN","ACKED","SENT","POSSIBLY_SENT","REJECTED","CANCEL_PROVEN_NOT_SENT"]){
    const html = render({data:[{...order,state,failure:allowance,cancel_state:"CANCEL_PROVEN_NOT_SENT"}]},lang);
    assert.ok(!html.includes(hint));
  }
  assert.ok(render({data:[{...order,failure:{...allowance,source:"venue"}}]},lang).includes(fallback));
  for(const state of ["UNKNOWN","ACKED","SENT"]){
    assert.ok(!render({data:[{...order,state,cancel_state:"CANCEL_PROVEN_NOT_SENT"}]},lang).includes(risk));
  }
  for (const failure of [null,{source:"local",category:"UNCLASSIFIED"},{source:"local",category:"private text"}]){
    const html = render({data:[{...order,failure}]},lang);
    assert.ok(html.includes(fallback) && !html.includes("private text"));
  }
}
console.log("PASS: per-order manual, strategy and history failure text, Chinese and English, unknown and cancellation controls");
