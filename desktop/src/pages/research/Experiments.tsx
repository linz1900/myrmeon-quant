import { SeriesResult } from "./SeriesResult";
import { EventStudy } from "./EventStudy";
import { Study, LinkedStudy } from "./Study";
import { ArchivedEntries } from "./ArchivedEntries";
import { PortfolioReturns } from "./PortfolioReturns";
import { Step } from "./EntryContext";
import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { experimentRequest } from "../../api";
import { t, utc, type Language } from "../../i18n";
import { useAutoQuery } from "../../refresh";
import { linkLimit, reportLinkPage, type Cursor } from "./reportLinkPage";

type Row = {
  source: "NATIVE" | "EXTERNAL"; status: string; created_at_ns: string;
  experiment_id?: string; task_id?: string; hypothesis?: string;
  market: string; sample_size?: number; result?: string;
};
type Page = { experiments: Row[]; before: Cursor | null };
type Detail = {
  experiment: {
    experiment_id:string; report: { id: string; sha256: string }; task_ids: string[]; parent_id?: string;
    parameter_version:string; parameters:Record<string,unknown>; evidence:{id:string;sha256:string}[];
    direction:string; hypothesis:string; execution:string; latency:string; fees:string; slippage:string;
    contract:string; result:string; status:string;
  };
  integrity: { report: string; evidence: string[] };
};
type Links = { language: Language; onRun: (id: string) => void; onSelect: (id: string) => void };

export function ReportLinks({ id, digest, language, onRun, onSelect, tasks }: Links & {
  id: string; digest: string; tasks: string[];
}) {
  const [pages, setPages] = useState<Cursor[]>([]);
  const auto = useAutoQuery(true);
  const related = useQuery({
    queryKey: ["report-experiments", id, digest, pages.length],
    queryFn: ({signal}) => reportLinkPage(pages.length, signal, before =>
      experimentRequest<Page>("list", {report_id: id, report_sha256: digest, limit: linkLimit, ...(before && {before})})),
    staleTime: 0, retry: false, ...auto,
  });
  const page = related.isSuccess && !related.isFetching ? related.data : undefined;
  useEffect(() => {
    if (page && page.pages.length < pages.length) setPages(page.pages);
  }, [page, pages.length]);
  return <div className="toolbar">
    <strong>{t(language, "experimentLinks")}</strong>
    {related.isFetching && <span role="status">{t(language, "loading")}</span>}
    {related.error && <span className="error">{String(related.error)}</span>}
    {related.isError && pages.length > 0 &&
      <button onClick={() => setPages(pages.slice(0, -1))}>{t(language, "experimentPrevious")}</button>}
    {tasks.map(task => <button key={task} className="link" onClick={() => onRun(task)}>{task}</button>)}
    {page?.experiments.map(row =>
      <button className="link" key={row.experiment_id} onClick={() => onSelect(row.experiment_id!)}>
        {row.hypothesis} · {row.experiment_id?.slice(0, 12)}
      </button>)}
    {page && !page.experiments.length && !tasks.length && t(language, "experimentNone")}
    {page && page.experiments.length > 0 && <>
      <button disabled={!page.previous} onClick={() => setPages(page.previous!)}>{t(language, "experimentPrevious")}</button>
      <span>{page.range}</span>
      <button disabled={!page.next} onClick={() => setPages(page.next!)}>{t(language, "experimentNext")}</button>
    </>}
  </div>;
}

const sources = { ALL: "experimentAll", NATIVE: "experimentNative", EXTERNAL: "experimentExternal" } as const;

export function ExperimentList({language, selected, selectedRun, onRun, onSelect, onReport}: Links & {
  selectedRun?: string | null;
  selected: string | null; onReport: (id: string, digest: string) => void;
}) {
  const [source, setSource] = useState<keyof typeof sources>("ALL");
  const [pages, setPages] = useState<Cursor[]>([]);
  const before = pages.at(-1);
  const auto = useAutoQuery(true);
  const page = useQuery({
    queryKey: ["runs", "timeline", source, before],
    queryFn: () => experimentRequest<Page>("list", {source, limit: 25, ...(before && {before})}),
    retry: false, ...auto,
  });
  const detail = useQuery({
    queryKey: ["external-experiment", selected],
    queryFn: () => experimentRequest<Detail>("read", {experiment_id: selected}),
    enabled: !!selected, retry: false, meta: {autoRefresh: !!selected},
  });
  const record = detail.data?.experiment;
  const zh=language==="zh";
  const verified=detail.data?.integrity.report==="VERIFIED" && detail.data.integrity.evidence.every(x=>x==="VERIFIED");
  const run=record?.parameter_version==="external-cohort/1" && record.parameters.run_id;
  return <>
    <section className="backtest-history" aria-label={t(language, "runs")}>
      <div className="tabs" role="group" aria-label={t(language, "experimentSource")}>
        {(Object.keys(sources) as (keyof typeof sources)[]).map(key =>
          <button key={key} aria-pressed={key === source} className={source === key ? "tab on" : "tab"}
            onClick={() => { setSource(key); setPages([]); }}>{t(language, sources[key])}</button>)}
      </div>
      {page.isPending && <p role="status">{t(language, "loading")}</p>}
      {page.error && <div role="alert">
        <p className="error">{t(language, "backtestsReadFailed")}</p>
        <button disabled={page.isFetching} onClick={() => void page.refetch()}>{t(language, "reloadList")}</button>
      </div>}
      {page.data && !page.error && !page.isFetching && !page.data.experiments.length && <p className="research-prompt">{t(language, "noRuns")}</p>}
      {page.data?.experiments.length ? <div className="table-wrap"><table className="experiment-list">
        <thead><tr>
          <th scope="col">{zh ? "实验 / 来源" : "Experiment / source"}</th>
          <th scope="col">{t(language, "experimentMarket")}</th>
          <th scope="col">{t(language, "experimentState")}</th>
          <th scope="col">{t(language, "experimentResult")}</th>
          <th scope="col" className="samples">{t(language, "experimentSamples")}</th>
          <th scope="col">{zh ? "创建时间" : "Created"} (UTC)</th>
        </tr></thead>
        <tbody>{page.data.experiments.map(row => {
          const active = row.task_id ? row.task_id === selectedRun : !!row.experiment_id && row.experiment_id === selected;
          return <tr key={row.task_id ?? row.experiment_id} className={active ? "selected" : undefined}>
            <td><button className="link" title={row.task_id ?? row.experiment_id} aria-current={active || undefined}
              onClick={() => row.task_id ? onRun(row.task_id) : onSelect(row.experiment_id!)}>
              {row.hypothesis || row.task_id || row.experiment_id}</button>
              <small>{t(language, sources[row.source])}</small></td>
            <td data-label={t(language, "experimentMarket")}>{row.market ?? "—"}</td>
            <td data-label={t(language, "experimentState")}>{row.status}</td>
            <td data-label={t(language, "experimentResult")}>{row.result ?? "—"}</td>
            <td className="samples" data-label={t(language, "experimentSamples")}>{row.sample_size ?? "—"}</td>
            <td data-label={zh ? "创建时间 (UTC)" : "Created (UTC)"}>{utc(row.created_at_ns)}</td>
          </tr>;
        })}</tbody>
      </table></div> : null}
      <div className="backtest-footer">
        <span>{t(language, "independentRunsHint")}</span>
        {(pages.length > 0 || page.data?.before) && <div className="toolbar">
          <button disabled={!pages.length} onClick={() => setPages(pages.slice(0, -1))}>{t(language, "experimentPrevious")}</button>
          <span>{pages.length + 1}</span>
          <button disabled={!page.data?.before} onClick={() => setPages([...pages, page.data!.before!])}>{t(language, "experimentNext")}</button>
        </div>}
      </div>
    </section>
    <details className="backtest-tools">
      <summary>{zh?"高级工具":"Advanced tools"} <span>{zh?"查询运行结果 · 外部模拟估算":"Run lookup · External estimates"}</span></summary>
      <SeriesResult zh={zh} />
      <Study language={language} onSelect={onSelect} />
    </details>
    {detail.error && <p className="error">{String(detail.error)}</p>}
    {record && detail.data && <section>
      <h3>{t(language, "experimentExternal")} · {t(language, "experimentDetails")}</h3>
      <div className="toolbar">
        <button disabled={detail.data.integrity.report !== "VERIFIED"}
          onClick={() => onReport(record.report.id, record.report.sha256)}>{t(language, "experimentOriginal")}</button>
        {record.parent_id && <button onClick={() => onSelect(record.parent_id!)}>{record.parent_id}</button>}
        {record.task_ids.map(task => <button key={task} onClick={() => onRun(task)}>{task}</button>)}
      </div>
      <p><b>{record.hypothesis}</b> · {record.contract} · {record.status}</p>
      {!verified && <p role="alert" className="error">{zh?"报告或证据未通过完整性核验，逐笔展示已停用。":"Report or evidence unverified. Entries unavailable."}</p>}
      {typeof run==="string" && /^[0-9a-f]{64}$/.test(run) ? (
        verified && selected && <LinkedStudy key={selected} run={run} experiment={selected} language={language}/>
      ) : <>
        {verified && selected && (record.parameters.event_mapping != null || record.evidence.some(x=>x.id.endsWith(".events.json"))) &&
          <EventStudy key={selected} zh={zh} experiment={selected}/>}
        <div className="entry-path">
          <Step title={zh?"入场条件 · 登记说明":"Entry · Registered rules"} value={record.direction}>{record.execution}</Step>
          <Step title={zh?"时机与滑点":"Timing and slippage"} value={record.latency}>{record.slippage}</Step>
          <Step title={zh?"手续费假设":"Fee assumptions"} value={record.fees}>{record.result}</Step>
        </div>
        <div className="entry-params">{Object.entries(record.parameters).map(([k,v])=>
          typeof v!=="object" || (Array.isArray(v)&&v.length<=5) ?
          <span key={k}>{k} <b>{JSON.stringify(v)}</b></span>:null)}</div>
        {verified && selected && record.evidence.some(x=>x.id.toLowerCase().endsWith(".zip")) &&
          <ArchivedEntries key={selected} experiment={selected} evidence={record.evidence} zh={zh}/>}
      </>}
      {verified && !detail.isError && selected && record.experiment_id === selected
        && detail.data.integrity.evidence.length === record.evidence.length &&
        <PortfolioReturns key={selected} experiment={selected} evidence={record.evidence} zh={zh}/>}
      <details className="entry-details"><summary>{zh?"实验详情与核验记录":"Experiment details and verification"}</summary>
        <pre>{JSON.stringify({integrity: detail.data.integrity, ...record}, null, 2)}</pre>
      </details>
    </section>}
  </>;
}
