import { useState } from "react";
import { experimentRequest } from "../../api";

type Timing = {n: number; p50_ms?: number; p95_ms?: number; p99_ms?: number};
type Result = {status: string; summary?: {
  timing?: Record<string, Timing>;
  ticks?: number | Record<string, number>;
  reference_counts?: Record<string, number>;
  reference_gaps?: Record<string, number>;
  book_selections?: Record<string, number>;
  book_route_events?: Record<string, number>;
  feed_issues?: Record<string, number>;
  unready_tick_errors?: Record<string, number>;
  book_archives?: Record<string, number>;
  paper?: unknown;
  execution?: Array<{variant: string; basis: string; delay_ms: number; slippage_ticks: number;
    counts: Record<string, number>; fee: string; paid_including_fee: string;
    paired_cost: {paired_fills: number; mean_paid_per_share_delta: string | null}}>;
}};

export function SeriesResult({zh}: {zh: boolean}) {
  const [id,setId] = useState("");
  const [data,setData] = useState<Result>();
  const [busy,setBusy] = useState(false);
  const [error,setError] = useState("");
  const report = data?.summary;
  const validId = /^[0-9a-f]{64}$/.test(id);
  async function load() {
    setBusy(true); setError(""); setData(undefined);
    try { setData(await experimentRequest<Result>("series",{run_id:id})); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }
  const counts = (rows?: Record<string,number>) =>
    Object.entries(rows ?? {}).map(([k,v]) => [k,v].join(" ")).join(" · ") || "—";
  return <details className="panel">
    <summary>{zh?"查询已有的影子交易或模拟交易结果":"Look up a shadow or paper run"}</summary>
    <p>{zh?"粘贴已有的运行 ID。查询只读取结果，不会启动新任务。":"Paste an existing run ID. Looking it up won’t start a new run."}</p>
    <div className="toolbar">
      <input className="run-lookup" aria-label={zh?"运行 ID":"Run ID"} placeholder={zh?"输入运行 ID":"Run ID"} disabled={busy}
        value={id} onChange={e=>{setId(e.target.value.trim());setData(undefined);setError("");}}/>
      <button type="button" disabled={busy || !validId} onClick={load}>
        {zh?"查看结果":"View results"}</button>
    </div>
    {id && !validId && <p role="status">{zh?"运行 ID 应为 64 位，仅含数字和小写字母 a–f。":"Use all 64 characters (0–9 and a–f)."}</p>}
    {error && <p role="alert">{error}</p>}
    {data && <p>{data.status}</p>}
    {report && <div style={{overflowX:"auto"}}>
      <p>{zh?"行情样本":"Observations"} · {counts(report.reference_counts)}</p>
      <p>{zh?"缺口":"Gaps"} · {counts(report.reference_gaps)}</p>
      <p>{zh?"预测市场盘口选用次数":"Prediction book selections"} · {counts(report.book_selections)}</p>
      <p>{zh?"行情路由记录":"Book route events"} · {counts(report.book_route_events)}</p>
      <p>{zh?"行情异常":"Feed issues"} · {counts(report.feed_issues)}</p>
      <p>{zh?"盘口未就绪时的输入错误":"Input errors on unready ticks"} · {counts(report.unready_tick_errors)}</p>
      <p>{zh?"盘口归档":"Book archives"} · {counts(report.book_archives)}</p>
      <p>{zh?"决策":"Decisions"} · {typeof report.ticks==="number"?report.ticks:counts(report.ticks)}</p>
      {report.timing && <table><thead><tr><th>{zh?"时间指标 (ms)":"Timing (ms)"}</th><th>n</th>
        <th>P50</th><th>P95</th><th>P99</th></tr></thead><tbody>
        {Object.entries(report.timing).map(([name,t])=><tr key={name}><td>{name}</td><td>{t.n}</td>
          {[t.p50_ms,t.p95_ms,t.p99_ms].map((x,i)=><td key={i}>{x?.toFixed(2)??"—"}</td>)}</tr>)}
      </tbody></table>}
      {!!report.execution?.length && <table><thead><tr>
        {(zh?["版本","依据","延迟 ms","滑点","结果","含费支出","费用","配对数","每份成本差"]:
          ["Variant","Basis","Delay ms","Ticks","Results","Paid incl. fee","Fee","Pairs","Cost Δ/share"])
          .map(h=><th key={h}>{h}</th>)}</tr></thead><tbody>
        {report.execution.map((r,i)=><tr key={i}><td>{r.variant}</td><td>{r.basis}</td><td>{r.delay_ms}</td>
          <td>{r.slippage_ticks}</td><td>{counts(r.counts)}</td><td>{r.paid_including_fee}</td><td>{r.fee}</td>
          <td>{r.paired_cost.paired_fills}</td><td>{r.paired_cost.mean_paid_per_share_delta??"—"}</td></tr>)}
      </tbody></table>}
      {report.paper!=null && <details><summary>{zh?"模拟交易原始数据":"Raw paper trading data"}</summary>
        <pre>{JSON.stringify(report.paper,null,2)}</pre></details>}
    </div>}
  </details>;
}
