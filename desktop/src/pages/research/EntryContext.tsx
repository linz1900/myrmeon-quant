import { EventStudy } from "./EventStudy";
import { useState, type ReactNode } from "react";
import type { Language } from "../../i18n";

type Scalar = string | number;
export type Signal = {
  asset: string; market: string; slot: Scalar; reason: string; side: 0 | 1;
  observations: [Scalar, Scalar][]; signal_at: Scalar; observed_at: Scalar; delay: Scalar;
  target: Scalar; sample?: Scalar; wait?: Scalar; bid?: Scalar; price?: Scalar; size?: Scalar;
  budget: Scalar; cash_before: Scalar; occupied: Scalar; principal_cap: Scalar;
  qty?: Scalar; paid?: Scalar; fee?: Scalar; spent?: Scalar; partial?: boolean;
  checks: string[]; settled_at?: Scalar; net?: Scalar; won?: number; settlement?: string;
};
type Rule = { signal: string; lead_min: Scalar; lead_max: Scalar; minimum: Scalar; pullback: Scalar;
  min_qty: Scalar; min_notional: Scalar; wait: Scalar };
export type StudyPage = {
  run_id: string; state: string; experiment_id: string; evidence: string; entry_rule?: Rule;
  scenario_count: number; matched: number; next_offset: number | null;
  export: { id: string; sha256: string };
  scenario: { scenario: number; delay: Scalar; extra: Scalar; curve: string | object; total_at_cost:Scalar; fees:Scalar; settled:number; wins:number; unsettled:number; drawdown:Scalar; signals: number; available: number;
    paired: { n: number }; estimated: number; reasons: Record<string, number>; sampling_warning: boolean };
  audit: object; rows: Signal[];
};

const reasons: Record<string, [string, string]> = {
  PENDING_QUOTE: ["前笔仍在等待报价", "Prior order awaiting quote"],
  AMBIGUOUS_TRADE: ["同刻成交顺序不明", "Trade order at this timestamp is ambiguous"],
  ESTIMATED: ["估算买入", "Estimated buy"], PENDING_SETTLEMENT: ["前笔尚未结算", "Prior position unsettled"],
  STOP_TARGET: ["已到停止目标", "Stop target reached"], NO_BOOK: ["缺少盘口", "No book"],
  NO_TRADE: ["缺少成交样本", "No trade sample"], GAP: ["行情有缺口", "Data gap"],
  STALE: ["等待超时", "Sample too late"], STALE_SOURCE: ["源行情过旧", "Stale source"],
  CROSSED: ["盘口价格无效", "Invalid spread"], INVALID_PRICE: ["价格无效", "Invalid price"],
  BUDGET_MIN_QTY: ["预算不够买最低份数", "Budget below minimum size"],
  BELOW_MINIMUM: ["低于最小订单", "Below order minimum"], DEPTH: ["深度不足", "Insufficient depth"],
  FEE_CAP: ["含费超预算", "Fees exceed budget"], NOTIONAL: ["金额不足", "Below minimum value"],
  OUTSIDE_HOLDOUT: ["超出验证区间", "Outside holdout"], CLOSED: ["已关闭", "Closed"],
  EXPIRED: ["已到期", "Expired"], UNKNOWN: ["缺少结算证据", "Settlement unknown"],
  UNSETTLED: ["期末未结算", "Open at end"],
};
export function reasonLabel(key: string, zh: boolean) { return reasons[key]?.[zh ? 0 : 1] ?? key; }

export function clock(seconds?: Scalar) {
  if (seconds == null || seconds === "") return "—";
  const d = new Date(Math.round(Number(seconds) * 1000));
  return Number.isFinite(+d) ? d.toISOString().slice(0,23).replace("T"," ") : "—";
}
export function numberText(v?: Scalar, digits = 8) {
  if (v == null || v === "" || !Number.isFinite(Number(v))) return "—";
  return Number(Number(v).toFixed(digits)).toString();
}
export function Step({title, value, children}: {
  title: string; value: ReactNode; children: ReactNode;
}) {
  return <div className="entry-step">
    <span>{title}</span><strong>{value}</strong><div>{children}</div>
  </div>;
}

export function Picker({labels, selected, select, zh}: {
  labels: string[]; selected: number; select: (i: number) => void; zh: boolean;
}) {
  return <div className="entry-picker">
    <button type="button" disabled={!selected} onClick={()=>select(selected-1)}
      aria-label={zh?"上一笔":"Previous entry"}>‹</button>
    <select aria-label={zh?"选择记录":"Choose entry"} value={selected} onChange={e=>select(Number(e.target.value))}>
      {labels.map((label,i)=><option key={i} value={i}>{i+1} · {label}</option>)}
    </select>
    <button type="button" disabled={selected>=labels.length-1} onClick={()=>select(selected+1)}
      aria-label={zh?"下一笔":"Next entry"}>›</button>
  </div>;
}

function sideLabel(row: Signal, zh: boolean) {
  return row.side === 1 ? (zh?"看涨":"Up") : (zh?"看跌":"Down");
}

function SignalContext({row, rule, zh}: {row: Signal; rule?: Rule; zh: boolean}) {
  // Only these two observations use the Up convention. The execution quote already uses the chosen side.
  const points = row.observations.map(([t,p])=>({t, mid: row.side===1 ? Number(p) : 1-Number(p)}));
  if (points.length!==2) return <p>{zh?"方向由外部信号给定，未记录触发前的中价。":"Provided signal. No pre-entry midpoints recorded."}
    {" · "}{clock(row.observed_at)} UTC</p>;
  const [a,b]=points;
  const pullback = numberText(a.mid-b.mid);
  return <div className="entry-params">
    <span>{zh?"信号参考":"Signal reference"} <b>{numberText(a.mid)} → {numberText(b.mid)}</b></span>
    <div>
      <strong>{sideLabel(row,zh)}{zh?"侧中价回落 ":" midpoint fell "}{pullback}</strong>
      {rule?.signal==="mid_pullback_v1" && <div className="small muted">
        {zh?"首值区间 ":"Initial range "}{rule.lead_min}–{rule.lead_max}
        {" · "}{zh?"回落至少 ":"Drop ≥ "}{rule.pullback}{" · "}{zh?"末值至少 ":"Final ≥ "}{rule.minimum}
      </div>}
      {!row.side && <small>{zh?"看跌信号按 1 − 看涨中价计算":"Down signal uses 1 − Up midpoint"}</small>}
    </div>
  </div>;
}

export function StudyEntries({page,language}: {page: StudyPage; language: Language}) {
  const zh = language==="zh";
  const [index,setIndex]=useState(()=>Math.max(0,page.rows.findIndex(x=>x.reason==="ESTIMATED")));
  const row=page.rows[index] ?? page.rows[0];
  if (!row) return <p>{zh?"这个情景没有符合筛选的信号。":"No matching signals in this scenario."}</p>;
  const estimated=row.reason==="ESTIMATED";
  const proxy=page.evidence==="TRADE_PROXY";
  const mode = proxy ? (zh?"成交代理":"Trade proxy") : page.evidence==="ARCHIVE_MID"
    ? (zh?"中价估算":"Midpoint estimate") : (zh?"首帧盘口估算":"Next book estimate");
  const outcome = row.settled_at!=null && row.net!=null;
  const ask=page.evidence==="NEXT_BOOK" && row.price!=null ? Number(row.price)-Number(page.scenario.extra) : null;
  const lag=row.wait!=null?Number(row.delay)+Number(row.wait):null;
  const n=numberText;
  return <section className="entry-context">
    <div className="entry-head">
      <h3>{zh?"入场复盘":"Entry review"} · {mode}</h3>
      <Picker zh={zh} selected={index} select={setIndex} labels={page.rows.map(x=>
        [x.asset.toUpperCase(),sideLabel(x,zh),x.market,reasonLabel(x.reason,zh)].join(" · "))}/>
    </div>
    <p className="muted small">{zh?"历史模拟，非原生成交。信号之后的样本仅用于估价。":"External simulation. Samples after the signal only price the estimate."}</p>
    <SignalContext row={row} rule={page.entry_rule} zh={zh}/>
    <EventStudy zh={zh} run={page.run_id} scenario={page.scenario.scenario} event={row.market} experiment={page.experiment_id}/>
    <div className="entry-path">
      <Step title={zh?"信号 · UTC":"Signal · UTC"} value={sideLabel(row,zh)+" · "+row.asset.toUpperCase()}>
        {clock(row.signal_at)}<br/>{zh?"可用资金 ":"Available "}{n(row.cash_before)} · {zh?"预算 ":"Budget "}{n(row.budget)}
      </Step>
      <Step title={zh?"取样时点 · 距信号":"Sample · Time since signal"} value={lag==null?"—":"+"+n(lag)+" s · "+clock(row.sample).slice(11)}>
        {zh?"设定延迟 ":"Delay "}{n(row.delay)} s · {row.wait!=null ? (zh?"另等 ":"Wait ")+n(row.wait)+" s" :
          (zh?"无样本":"No sample")}<br/>
        {row.bid!=null && !proxy && <>{zh?"买一 ":"Bid "}{n(row.bid)} · </>}
        {ask!=null && <>{zh?"卖一 ":"Ask "}{n(ask)}<br/></>}
        {proxy?(zh?"成交份数 ":"Trade size "):(zh?"卖一份数 ":"Ask size ")}{n(row.size)}
      </Step>
      <Step title={estimated?(row.partial?(zh?"部分估算买入":"Partial estimate"):reasonLabel(row.reason,zh)):(zh?"跳过":"Skipped")}
        value={estimated?n(row.qty)+(zh?" 份 × ":" shares × ")+n(row.price):reasonLabel(row.reason,zh)}>
        {estimated ? <>{zh?"含费支出 ":"Total cost "}{n(row.spent)} · {zh?"费用 ":"Fee "}{n(row.fee)}</> :
          <>{zh?"候选价 ":"Candidate "}{n(row.price)}{row.reason==="PENDING_SETTLEMENT" && <> · {zh?"占用 ":"Committed "}{n(row.occupied)}</>}
            {page.entry_rule && row.reason==="BUDGET_MIN_QTY" && <> · {zh?"至少 ":"Min "}{page.entry_rule.min_qty}{zh?" 份":" shares"} · {zh?"本金上限 ":"Principal cap "}{n(row.principal_cap)}</>}</>}
        <br/>{zh?"每份模拟加价 ":"Added cost/share "}{n(page.scenario.extra)}
      </Step>
      <Step title={zh?"事后结果 · 净损益":"Later outcome · Net P&L"} value={outcome?
        <span className={Number(row.net)<0?"error":"ok-text"}>{Number(row.net)>0?"+":""}{n(row.net)}</span>:"—"}>
        {outcome ? clock(row.settled_at)+" UTC" : estimated ? reasonLabel(row.settlement??"UNKNOWN",zh) : (zh?"未买入":"No purchase")}
      </Step>
    </div>
    {!estimated && row.checks.length>1 && <p>{row.checks.map(k=>reasonLabel(k,zh)).join(" · ")}</p>}
    <details><summary>{zh?"本条原始记录":"Original entry"}</summary><pre>{JSON.stringify(row,null,2)}</pre></details>
  </section>;
}
