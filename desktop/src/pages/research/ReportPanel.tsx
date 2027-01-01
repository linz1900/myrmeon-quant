import { EventStudy } from "./EventStudy";
import { useEffect, useRef, useState } from "react";
import { Picker, Step } from "./EntryContext";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { FaultError, researchCancel, researchReport, researchResultExport } from "../../api";
import { useAutoQuery } from "../../refresh";
import { CandleChart } from "../../CandleChart";
import { Metric, StatusBadge } from "../../components/Primitives";
import { t, type Language } from "../../i18n";

function millis(value?: string|number|null) {
  return value==null || !/^\d+$/.test(String(value)) ? undefined : Number(BigInt(value) / 1000000n);
}

function stamp(value?: string|number|null) {
  const ms=millis(value);
  return ms===undefined?"—":new Date(ms).toISOString().slice(0,23).replace("T"," ");
}

function fraction(value: unknown): string {
  if (value === null || value === undefined || value === "") return "—";
  const number = Number(value);
  return Number.isFinite(number) ? `${(number * 100).toFixed(4)}%` : "—";
}

function CancelBacktest({taskId, task, zh}: {
  taskId: string; task: Record<string, unknown>; zh: boolean;
}) {
  const client = useQueryClient();
  const [confirm, setConfirm] = useState(false);
  const cancel = useMutation({
    mutationFn: () => researchCancel(taskId),
    retry: false,
    networkMode: "always",
    onSettled: async () => {
      setConfirm(false);
      await Promise.all([
        client.invalidateQueries({queryKey:["report",taskId]}),
        client.invalidateQueries({queryKey:["runs"]}),
      ]);
    },
  });
  if (task.cancel_error) return <p role="alert">{zh?"取消遇到错误，请核查任务状态。":"Cancellation error. Check the task status."}</p>;
  if (task.cancel_request || cancel.isSuccess) return <p role="status">
    {zh?"取消请求已记录，等待最终结果。":"Cancellation requested. Waiting for the final outcome."}
    {task.backtest_service==="OFFLINE" && (zh?" 回测服务未运行，尚未确认停止。":" Backtest service offline. Stop unconfirmed.")}
    {task.backtest_service==="UNKNOWN" && (zh?" 无法核实回测服务状态。":" Backtest service status unknown.")}
  </p>;
  if (task.backtest_service_owned !== true) return <p role="status">
    {zh?"无法确认本地回测服务已接管此任务，不能在此取消。":"Local backtest service ownership unverified. Cancellation unavailable."}
  </p>;
  const code = cancel.error instanceof FaultError ? cancel.error.code : "UNKNOWN";
  return <>
    {cancel.isError && <p role="alert">{zh?"取消未确认，请核对任务状态。":"Cancellation unconfirmed. Check task status."} {code}</p>}
    {confirm ? <>
      <p>{zh?"请求停止此回测？已完成的结果会保留。":"Request cancellation of this backtest? Completed results will be kept."}</p>
      <button disabled={cancel.isPending} onClick={()=>cancel.mutate()}>{zh?"确认取消":"Confirm cancellation"}</button>
      <button disabled={cancel.isPending} className="ghost" onClick={()=>setConfirm(false)}>{zh?"继续运行":"Keep running"}</button>
    </> : <button disabled={cancel.isPending} onClick={()=>setConfirm(true)}>{zh?"取消回测":"Cancel backtest"}</button>}
  </>;
}

function reportErrorMessage(error: Error, language: Language) {
  if (error instanceof FaultError) {
    switch (error.code) {
      case "NATIVE_REPORT_UNVERIFIED": return t(language, "reportUnverified");
      case "NATIVE_REPORT_UNAVAILABLE": return t(language, "reportUnavailable");
      case "NATIVE_REPORT_CHANGED": return t(language, "reportChanged");
      case "NATIVE_REPORT_INDEX_MISMATCH": return t(language, "reportIndexMismatch");
      case "TASK_NOT_FOUND": return language === "zh"
        ? "任务不存在或不属于当前用户，无法在此取消。"
        : "Task not found or unavailable to this user. Cancellation unavailable.";
    }
  }
  return String(error);
}

export function ReportPanel({
  language,
  taskId,
  stepMs,
  onStep,
  onBack,
}: {
  language: Language;
  taskId: string;
  stepMs: number;
  onStep: (value: number) => void;
  onBack: () => void;
}) {
  // Mounted only while a run is selected: the open report is part of the current view.
  const auto = useAutoQuery(true);
  const report = useQuery({
    queryKey: ["report", taskId, stepMs],
    queryFn: () => researchReport(taskId, stepMs),
    retry: false,
    ...auto,
    refetchInterval: (query) => ["ACCEPTED", "QUEUED", "RUNNING"].includes(String(query.state.data?.task.state))
      ? 2500 : auto.refetchInterval,
  });
  const client = useQueryClient();
  const active = useRef<string | null>(null);
  const state = report.data?.task.state;
  useEffect(() => {
    if (state==="RUNNING" || state==="QUEUED") active.current=taskId;
    else if (state && active.current===taskId) {
      active.current=null;
      void client.invalidateQueries({queryKey:["runs"]});
    }
  },[client,taskId,state]);
  const [selection,setSelection]=useState(0);
  const entries=report.data?.report?.entries??[];
  const entry=entries[selection]??entries[0];
  const zh=language==="zh";
  const summary = report.data?.report?.equity_summary;
  const outcome = report.data?.report?.study_outcome;
  const verdict = report.data?.task.result_verdict;
  const digest = report.data?.report?.report_sha256;
  const saveSummary = useMutation({ mutationFn: researchResultExport });
  const showReturn = outcome === "FILLED" && verdict === "COMPLETE" &&
    report.data?.task.result_may_be_presented_as_complete === true;
  const asset = summary?.quote_asset ? String(summary.quote_asset) : "";
  const money = (value: unknown) => (value === null || value === undefined ? "—" : `${String(value)} ${asset}`.trim());
  const sources = report.data?.report?.data_quality?.sources ?? [];

  return (
    <article className="panel run-report" aria-labelledby="report-title">
      <div className="page-head">
        <div>
          <h2 id="report-title">{zh ? "回测结果" : "Backtest results"}</h2>
          <code className="muted">{taskId}</code>
        </div>
        <button className="ghost" onClick={onBack}>
          {t(language, "back")}
        </button>
      </div>
      {report.isPending ? (
        <p role="status" className="muted">
          {t(language, "loading")}
        </p>
      ) : null}
      {report.error ? <p role="alert" className="error">{reportErrorMessage(report.error, language)}</p> : null}
      {!report.error && report.data && <p role="status">{[report.data.task.state, report.data.task.detail].filter(Boolean).map(String).join(" · ")}</p>}
      {!report.error && report.data?.task.task_id===taskId && report.data.task.task_type==="BACKTEST"
        && (["QUEUED","RUNNING"].includes(String(report.data.task.state))
          ? <CancelBacktest key={taskId} taskId={taskId} task={report.data.task} zh={zh}/>
          : <p className="muted small">{zh?"仅排队中或运行中的回测可以请求取消。":"Only queued or running backtests can be canceled."}</p>)}
      {!report.error && report.data?.report ? (
        <>
          <p>{[outcome, ...(report.data.report.venue_dispositions ?? [])].filter(Boolean).join(" · ")}</p>
          {report.data.task.result_may_be_presented_as_complete !== true &&
            <p className="error">{t(language, report.data.task.result_may_be_presented_as_complete === false
              ? "incompleteStudy" : "coverageUnknown")}</p>}
          {digest && typeof verdict === "string" && (
            <button disabled={saveSummary.isPending || report.isError}
                    onClick={() => saveSummary.mutate({ taskId, sha256: digest, verdict })}>
              {t(language, "exportResultSummary")}
            </button>
          )}
          {saveSummary.error && <p role="alert" className="error">{String(saveSummary.error)}</p>}
          {saveSummary.data?.saved && <p role="status">{saveSummary.data.path}</p>}
          <div className="metrics">
            <Metric label={t(language, "studyFees")} value={money(report.data.report.fees)} />
            <Metric label={t(language, "openingEquity")} value={money(summary?.opening_equity)} />
            <Metric label={t(language, "closingEquity")} value={money(summary?.closing_equity)} />
            <Metric label={t(language, "netReturn")} value={showReturn ? fraction(summary?.return_fraction) : "—"} />
            <Metric label={t(language, "maxDrawdown")} value={showReturn ? fraction(summary?.max_drawdown_fraction) : "—"} />
            <Metric label={t(language, "fills")} value={report.data.report.fills ?? "—"} />
          </div>
          {entry && <section className="entry-context">
            <div className="entry-head">
              <h3>{zh?"订单复盘 · 原生回测":"Order review · Native Replay"}</h3>
              <Picker zh={zh} selected={entry===entries[0]?0:selection} select={setSelection} labels={entries.map(x=>
                [x.side,stamp(x.created_at_ns),x.state].join(" · "))}/>
            </div>
            <p className="small muted">{entry.instrument} · UTC · {zh?"委托记录不包含策略触发条件。":"Trigger conditions are not recorded in this order log."}</p>
            {entries.length<(report.data.report.orders??0) && <p>{zh?"仅展示前 ":"Showing first "}{entries.length} / {report.data.report.orders}</p>}
            {report.data.report.report_sha256 && entry.logical_order_id &&
              <EventStudy key={taskId} zh={zh} taskId={taskId} report={report.data.report.report_sha256} event={entry.logical_order_id}/>}
            <div className="entry-path">
              <Step title={zh?"委托 · 限价":"Order · Limit"} value={entry.side+" @ "+entry.limit_price}>
                {stamp(entry.created_at_ns)}<br/>{entry.buy_budget?(zh?"预算 ":"Budget ")+money(entry.buy_budget.max_total):(zh?"数量 ":"Qty ")+entry.qty}
              </Step>
              <Step title={zh?"模拟交易所到达":"Venue arrival"} value={stamp(entry.arrived_at_ns)}>{entry.venue_disposition??"—"}</Step>
              <Step title={zh?"成交量":"Filled quantity"} value={entry.filled_qty}>
                {zh?"已记录成交 ":"Recorded fills "}{entry.fill_count}
              </Step>
              <Step title={zh?"订单状态":"Order state"} value={entry.state}>
                {zh?"回报可见 ":"Report visible "}{stamp(entry.report_visible_at_ns)}
              </Step>
            </div>
            {entry.fills.length>0 && <div className="table-wrap"><table>
              <thead><tr>{(zh?["成交时间","成交价","数量","费用","回报可见"]:["Fill time","Price","Quantity","Fee","Report visible"]).map(k=><th key={k}>{k}</th>)}</tr></thead>
              <tbody>{entry.fills.map((f,i)=><tr key={i}><td>{stamp(f.at_ns)}</td><td>{f.price}</td><td>{f.qty}</td>
                <td>{f.fee} {f.fee_asset}</td><td>{stamp(f.visible_at_ns)}</td></tr>)}</tbody>
            </table></div>}
            {entry.fill_count>entry.fills.length && <p>{zh?"仅展示前 8 笔成交。":"Showing the first 8 fills."}</p>}
            <details><summary>{zh?"订单与成交明细":"Order and fill detail"}</summary><pre>{JSON.stringify(entry,null,2)}</pre></details>
          </section>}
          <div className="toolbar">
            {report.data.series?.series?.candles.length ? <label className="inline">
              {t(language, "interval")}
              <select value={stepMs} onChange={(event) => onStep(Number(event.target.value))}>
                <option value={60000}>auto / 1m</option>
                <option value={300000}>5m</option>
                <option value={900000}>15m</option>
              </select>
            </label> : null}
            <StatusBadge tone={verdict === "COMPLETE" ? "ok" : "warn"}>
              {String(verdict ?? "UNKNOWN")}
            </StatusBadge>
          </div>
          {report.data.report.chart_error ? <p className="warn-text">{report.data.report.chart_error}</p> : null}
          {report.data.series?.series?.candles.length ? <CandleChart
            language={language}
            orderMs={millis(entry?.created_at_ns)}
            series={report.data.series?.series ?? null}
            intervalMs={report.data.series?.interval_ms ?? stepMs}
            quality={report.data.series?.quality ?? null}
            emptyReason={report.data.series?.empty_reason ?? null}
          /> : <p className="muted">{zh?"没有可核验的逐笔成交行情可绘图。":"No verified trade series to chart."} {report.data.series?.empty_reason}</p>}
          <h3>{t(language, "sources")}</h3>
          <div className="table-wrap">
            <table>
              <caption className="visually-hidden">{t(language, "sources")}</caption>
              <thead>
                <tr>
                  <th scope="col">{zh ? "数据源别名" : "Source alias"}</th>
                  <th scope="col">{zh ? "行情频道" : "Channel"}</th>
                  <th scope="col">{t(language, "experimentState")}</th>
                  <th scope="col">{zh ? "输入 SHA-256" : "Input SHA-256"}</th>
                </tr>
              </thead>
              <tbody>
                {sources.map((row, index) => (
                  <tr key={`${String(row.alias)}-${index}`}>
                    <td>{String(row.alias ?? "")}</td>
                    <td>{String(row.channel ?? "")}</td>
                    <td>{String(row.status ?? "")}</td>
                    <td className="mono" title={String(row.input_sha256 ?? "")}>{row.input_sha256 ? String(row.input_sha256).slice(0, 16) + "…" : "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {report.data.report.prediction_settlement && <details>
            <summary>{t(language, "studySettlement")}</summary>
            <pre>{JSON.stringify(report.data.report.prediction_settlement, null, 2)}</pre>
          </details>}
          <details className="report-reference">
            <summary>{t(language, "reportDigest")}</summary>
            <code>{String(report.data.report.report_sha256 ?? "—")}</code>
          </details>
        </>
      ) : null}
    </article>
  );
}
