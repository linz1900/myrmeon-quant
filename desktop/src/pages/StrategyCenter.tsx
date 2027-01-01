import { useEffect, useMemo, useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { useQuery } from "@tanstack/react-query";
import {
  researchExportReveal, researchReportCopy, researchReportExport, researchReportMd, researchReports, researchRuns, researchStrategies,
  type ReportPage, type ReportRevision, type ReportRow, type StrategyRow,
} from "../api";
import { useAutoQuery, useRefreshVisible } from "../refresh";
import { ExperimentList, ReportLinks } from "./research/Experiments";
import { ReportPanel } from "./research/ReportPanel";
import "./research/strategyCenter.css";
import { NewBacktest } from "./research/NewBacktest";
import { MarkdownView } from "../components/Markdown";
import { TradingRecords } from "./lane/TradingRecords";
import { ManualLive } from "./lane/ManualLive";
import { t, type Language } from "../i18n";
import type { ManualLivePage, StrategyTab as Tab } from "../workbenchRoute";

const tabs: Record<Tab, string> = {
  strategies: "tabStrategies", experiments: "tabExperiments", reports: "tabReports",
  paper: "tabPaper", live: "tabLive",
};

function utc(ns: number | string | null | undefined): string {
  if (!ns) return "—";
  const value = typeof ns === "string" ? Number(ns) : ns;
  if (!Number.isFinite(value)) return "—";
  return new Date(value / 1e6).toISOString().replace("T", " ").slice(0, 19);
}

const groupSize = 50;

function latestRegistration(rows: StrategyRow[]) {
  return rows.find((row) => row.latest_registration === true)?.strategy_version ?? "—";
}

export function StrategyCenterPage({ language, initialTab = "strategies", initialLivePage }: {
  language: Language;
  initialTab?: Tab;
  initialLivePage?: ManualLivePage;
}) {
  const [tab, setTab] = useState<Tab>(initialTab);
  const [showExample, setShowExample] = useState(false);
  const openBacktests = (example: boolean) => {
    setExperiment(null);
    setSelectedRun(null);
    setNotice(null);
    setShowExample(example);
    setTab("experiments");
  };
  useEffect(() => { if (tab !== "experiments") setShowExample(false); }, [tab]);
  const [fundingTarget, setFundingTarget] = useState<string>();
  const [selectedStrategy, setSelectedStrategy] = useState<string | null>(null);
  const [groupPage, setGroupPage] = useState(0);
  const [selectedRun, setSelectedRun] = useState<string | null>(null);
  const [reportId, setReportId] = useState<string | null>(null);
  const [experiment, setExperiment] = useState<string | null>(null);
  const [pin, setPin] = useState<string>();
  const [reportOffset, setReportOffset] = useState(0);
  const [step, setStep] = useState(60_000);
  const [notice, setNotice] = useState<string | null>(null);

  // Each query joins the current view only on the tab that shows it, so manual refresh and
  // the timer share one scope: the visible tab plus any selected run/report.
  const strategiesAuto = useAutoQuery(tab === "strategies");
  const strategies = useQuery({ queryKey: ["strategies"], queryFn: researchStrategies, enabled: tab === "strategies", retry: false, ...strategiesAuto });
  const runsAuto = useAutoQuery(tab === "strategies" && !!selectedStrategy);
  const runs = useQuery({
    queryKey: ["runs", "strategy", selectedStrategy], queryFn: () => researchRuns(selectedStrategy!),
    enabled: tab === "strategies" && !!selectedStrategy, retry: false,
    ...runsAuto,
  });
  const reportsAuto = useAutoQuery(tab === "reports");
  const reports = useQuery({
    queryKey: ["reports", reportOffset], queryFn: () => researchReports({ offset: reportOffset }),
    enabled: tab === "reports", retry: false, ...reportsAuto,
  });
  const reportPage = reports.data;
  useEffect(() => {
    if (reportPage && reportOffset > 0 && reportOffset >= reportPage.total) {
      setReportOffset(Math.floor(Math.max(0, reportPage.total - 1) / reportPage.limit) * reportPage.limit);
    }
  }, [reportOffset, reportPage]);
  const refreshVisible = useRefreshVisible();

  // Switching a tab refreshes the data that tab shows. Queries keep their previous data
  // while fetching, so selection, pagination and chart state are preserved.
  useEffect(() => {
    refreshVisible();
  }, [tab, refreshVisible]);
  const strategyRows = strategies.data?.strategies ?? [];
  const runRows = runs.data?.runs ?? [];
  const reportRows = reports.data?.reports ?? [];

  const grouped = useMemo(() => {
    const map = new Map<string, StrategyRow[]>();
    for (const row of strategyRows) {
      if (!row.strategy_id) continue;
      const list = map.get(row.strategy_id) ?? [];
      list.push(row);
      map.set(row.strategy_id, list);
    }
    return [...map.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  }, [strategyRows]);

  const activeVersions = grouped.find(([id]) => id === selectedStrategy)?.[1] ?? [];
  const currentPage = Math.min(groupPage, Math.max(0, Math.ceil(grouped.length / groupSize) - 1));
  const visibleGroups = grouped.slice(currentPage * groupSize, (currentPage + 1) * groupSize);
  const strategyRuns = selectedStrategy
    ? runRows.filter((row) => row.strategy_id === selectedStrategy)
    : [];
  const reportDetailAuto = useAutoQuery(tab === "reports" && !!reportId);
  const reportDetail = useQuery({
    queryKey: ["report-md", reportId, pin],
    queryFn: () => researchReportMd(reportId as string, pin),
    enabled: tab === "reports" && !!reportId,
    retry: false,
    ...reportDetailAuto,
  });

  const openRun = (taskId: string) => {
    setExperiment(null);
    setSelectedRun(taskId);
    setTab("experiments");
  };

  return (
    <section className="page strategy-center">
      <h1 className="visually-hidden">{t(language, "strategies")}</h1>
      <div className="strategy-nav">
        <div className="tabs" role="tablist" aria-label={t(language, "strategies")}>
          {(Object.keys(tabs) as Tab[]).map((name) => (
            <button key={name} role="tab" aria-selected={tab === name} className={tab === name ? "tab on" : "tab"}
                    onClick={() => { if (tab !== name) setFundingTarget(undefined); setTab(name); }}>
              {t(language, tabs[name])}
            </button>
          ))}
        </div>
        {tab !== "paper" && tab !== "live" && (
          <button className="ghost" onClick={refreshVisible}>{t(language, "refresh")}</button>
        )}
      </div>

      {tab === "strategies" ? (
        <div className="split research-split">
          <div className="split-list">
            {strategies.isPending ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
            {strategies.error ? <div role="alert">
              <p className="error">{t(language, "strategyReadFailed")}</p>
              <button disabled={strategies.isFetching} onClick={() => void strategies.refetch()}>{t(language, "reloadList")}</button>
            </div> : null}
            {strategies.data && !strategies.error && !strategies.isFetching && grouped.length === 0 && <div className="research-start">
              <strong>{t(language, "noStrategies")}</strong>
              <p className="muted">{t(language, "firstBacktestHint")}</p>
              <button className="primary" onClick={() => openBacktests(true)}>{t(language, "firstBacktest")}</button>
            </div>}
            {grouped.length ? (
              <table>
                <caption className="visually-hidden">{t(language, "strategies")}</caption>
                <thead>
                  <tr>
                    <th scope="col">{t(language, "libraryStrategy")}</th>
                    <th scope="col">{t(language, "latestVersion")}</th>
                    <th scope="col">{t(language, "versions")}</th>
                  </tr>
                </thead>
                <tbody>
                  {visibleGroups.map(([id, versions]) => (
                    <tr key={id} className={selectedStrategy === id ? "selected" : ""}
                        onClick={() => { setSelectedStrategy(id); setSelectedRun(null); setReportId(null); }}>
                      <td><button type="button" aria-pressed={selectedStrategy === id}><bdi>{id}</bdi></button></td>
                      <td>{latestRegistration(versions)}</td>
                      <td>{versions.length}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {grouped.length > groupSize ? (
              <div className="toolbar">
                <button disabled={currentPage === 0} onClick={() => setGroupPage(currentPage - 1)}>
                  {language === "zh" ? "上一页" : "Previous"}
                </button>
                <span>{currentPage + 1} / {Math.ceil(grouped.length / groupSize)}</span>
                <button disabled={(currentPage + 1) * groupSize >= grouped.length} onClick={() => setGroupPage(currentPage + 1)}>
                  {language === "zh" ? "下一页" : "Next"}
                </button>
              </div>
            ) : null}
          </div>
          <div className="split-detail">
            {!selectedStrategy ? (
              grouped.length > 0 && <p className="research-prompt">{t(language, "pickStrategy")}</p>
            ) : (
              <>
                <div className="research-heading">
                  <div>
                    <h3><bdi>{selectedStrategy}</bdi></h3>
                    <p>{t(language, "latestVersion")} · {latestRegistration(activeVersions)}</p>
                  </div>
                  <button className="ghost" onClick={() => { setFundingTarget(selectedStrategy); setTab("live"); }}>
                    {t(language, "allocateStrategyFunds")}
                  </button>
                </div>
                <h4>{t(language, "versionHistory")}</h4>
                <div className="table-wrap">
                  <table>
                    <thead>
                      <tr>
                        <th scope="col">{t(language, "version")}</th>
                        <th scope="col">{t(language, "libraryManifest")}</th>
                        <th scope="col">{language === "zh" ? "登记时间" : "Registered"} (UTC)</th>
                      </tr>
                    </thead>
                    <tbody>
                      {activeVersions.map((row) => (
                        <tr key={row.strategy_ref ?? `${row.strategy_version}-${row.manifest_digest}`} title={row.strategy_ref ?? undefined}>
                          <td className="mono">{row.strategy_version ?? "—"}</td>
                          <td className="mono" title={row.manifest_digest ?? undefined}>{row.manifest_digest ? row.manifest_digest.slice(0, 16) + "…" : "—"}</td>
                          <td className="mono">{utc(row.registered_at_ns)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                <h4>{t(language, "relatedRuns")}</h4>
                {runs.isPending ? <p role="status">{t(language, "loading")}</p> : null}
                {runs.error ? <p role="alert" className="error">{String(runs.error)}</p> : null}
                {strategyRuns.length ? (
                  <div className="table-wrap">
                    <table>
                      <thead>
                        <tr><th scope="col">{t(language, "runIdentifier")}</th><th scope="col">{t(language, "experimentState")}</th><th scope="col">{t(language, "outcome")}</th><th scope="col" /></tr>
                      </thead>
                      <tbody>
                        {strategyRuns.map((row) => (
                          <tr key={row.task_id}>
                            <td className="mono run-identifier">{row.task_id}</td>
                            <td>{row.state}</td>
                            <td>{row.result_verdict ?? "—"}</td>
                            <td><button className="ghost" onClick={() => openRun(row.task_id)}>{t(language, "open")}</button></td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                ) : runs.isSuccess ? <p className="muted small">{t(language, "noStrategyRuns")}</p> : null}
                <h4>{t(language, "analysisReports")}</h4>
                {runs.isPending ? <p role="status">{t(language, "loading")}</p> : (
                  <RelatedReports key={selectedStrategy} language={language} strategyId={selectedStrategy}
                    taskIds={strategyRuns.map((run) => run.task_id).sort()} runsError={runs.error} runsRefreshing={runs.isFetching}
                    onOpen={(row) => { setPin(row.sha256); setReportId(row.id); setTab("reports"); }} />
                )}
                <p className="research-note">{t(language, "runRecordsHint")}</p>
              </>
            )}
          </div>
        </div>
      ) : null}

      {tab === "experiments" ? (
        <>
          <div className="new-backtest-row">
            <NewBacktest
              initiallyOpen={showExample}
              language={language}
              onAccepted={(taskId) => { setNotice(t(language, "runAccepted")); openRun(taskId); refreshVisible(); }}
              notify={setNotice}
            />
          </div>
          {notice ? <p className="muted small" role="status">{notice}</p> : null}
          <ExperimentList language={language} selected={experiment} selectedRun={selectedRun} onRun={openRun}
            onSelect={(id) => { setSelectedRun(null); setExperiment(id); }}
            onReport={(id, digest) => { setPin(digest); setReportId(id); setTab("reports"); }} />
          {selectedRun ? (
            <ReportPanel key={selectedRun} language={language} taskId={selectedRun} stepMs={step} onStep={setStep} onBack={() => setSelectedRun(null)} />
          ) : null}
        </>
      ) : null}

      {tab === "paper" ? <TradingRecords language={language} mode="PAPER" /> : null}
      {tab === "live" ? <ManualLive language={language} initialPage={fundingTarget ? "funding" : initialLivePage} fundingTarget={fundingTarget} /> : null}

      {tab === "reports" ? (
        <div className="split research-split">
          <div className="split-list">
            {reports.isPending ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
            {reports.error ? <div role="alert">
              <p className="error">{t(language, "reportsReadFailed")}</p>
              <button disabled={reports.isFetching} onClick={() => void reports.refetch()}>{t(language, "reloadList")}</button>
            </div> : null}
            {reportPage && Object.entries(reportPage.diagnostics).map(([id, diagnostic]) => (
              <p role="alert" className="error small" key={id}>{id} · {diagnostic.code}</p>
            ))}
            {reportPage && !reports.error && !reports.isFetching && !reportPage.total && !Object.keys(reportPage.diagnostics).length
              ? <div className="research-start">
                  <strong>{t(language, "noReports")}</strong>
                  <p className="muted">{t(language, "reportHint")}</p>
                  <button onClick={() => openBacktests(false)}>{t(language, "viewBacktests")}</button>
                </div> : null}
            <ReportPager language={language} offset={reportOffset} setOffset={setReportOffset}
                         page={reportPage} limit={400} fetching={reports.isFetching} />
            {reportRows.length ? (
              <ul className="report-list">
                {reportRows.map((row: ReportRow) => (
                  <li key={row.id} className={reportId === row.id ? "on" : ""}>
                    <button className="link" aria-pressed={reportId === row.id} onClick={() => { setPin(row.sha256); setReportId(row.id); }}>{row.title}</button>
                    <p className="muted small">
                      {[row.strategy_id, row.strategy_version, row.market, row.created_at].filter(Boolean).join(" · ") || row.id}
                    </p>
                  </li>
                ))}
              </ul>
            ) : null}
          </div>
          <div className="split-detail">
            {!reportId && reportRows.length > 0 && <p className="research-prompt">{t(language, "pickReport")}</p>}
            {reportDetail.isPending && reportId ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
            {reportDetail.error ? <p className="error">{String(reportDetail.error)}</p> : null}
            {reportDetail.data && !reportDetail.isError ? (
              <>
                <ReportActions key={JSON.stringify(["actions", reportDetail.data.id, reportDetail.data.sha256])}
                  report={reportDetail.data} language={language} />
                <ReportLinks key={JSON.stringify([reportDetail.data.id, reportDetail.data.sha256])}
                  id={reportDetail.data.id} digest={reportDetail.data.sha256} language={language} onRun={openRun}
                  tasks={reportDetail.data.task_ids}
                  onSelect={(id) => { setSelectedRun(null); setExperiment(id); setTab("experiments"); }} />
                <MarkdownView markdown={reportDetail.data.markdown} />
              </>
            ) : null}
          </div>
        </div>
      ) : null}
    </section>
  );
}

function ReportPager({ language, offset, setOffset, page, limit, fetching }: {
  language: Language;
  offset: number;
  setOffset: (offset: number) => void;
  page?: ReportPage;
  limit: number;
  fetching: boolean;
}) {
  const step = page?.limit ?? limit;
  if (!offset && (!page || page.total <= step)) return null;
  return (
    <div className="toolbar">
      <button disabled={!offset || fetching} onClick={() => setOffset(Math.max(0, offset - step))}>
        {t(language, "experimentPrevious")}
      </button>
      {page && offset < page.total && <span>{offset + 1}–{offset + page.reports.length} / {page.total}</span>}
      <button disabled={!page || offset + step >= page.total || fetching} onClick={() => setOffset(offset + step)}>
        {t(language, "experimentNext")}
      </button>
    </div>
  );
}

function RelatedReports({ language, strategyId, taskIds, runsError, runsRefreshing, onOpen }: {
  language: Language;
  strategyId: string;
  taskIds: string[];
  runsError: unknown;
  runsRefreshing: boolean;
  onOpen: (row: ReportRow) => void;
}) {
  const [offset, setOffset] = useState(0);
  const auto = useAutoQuery(true);
  const related = useQuery({
    queryKey: ["reports", "strategy", strategyId, taskIds, offset],
    queryFn: () => researchReports({ strategyId, taskIds, offset, limit: 50 }),
    retry: false,
    ...auto,
  });
  const page = related.data;
  useEffect(() => {
    if (page && offset > 0 && offset >= page.total) {
      setOffset(Math.floor(Math.max(0, page.total - 1) / page.limit) * page.limit);
    }
  }, [page, offset]);
  const incomplete = !!runsError || !!related.error || !!Object.keys(page?.diagnostics ?? {}).length;
  return (
    <>
      {runsRefreshing || related.isFetching || related.isPending ? <p role="status">{t(language, "loading")}</p> : null}
      {incomplete ? <p role="alert" className="error">
        {language === "zh" ? "关联报告可能不完整或已过期。" : "Related reports may be incomplete or out of date."}
        {String(related.error ?? runsError ?? "")}
      </p> : null}
      {page?.reports.length ? (
        <ul className="report-list">
          {page.reports.map((row) => (
            <li key={row.id}>
              <button className="link" onClick={() => onOpen(row)}>{row.title}</button>
              <span className="muted small"> · {row.created_at ?? utc(row.modified_at_ns)}</span>
            </li>
          ))}
        </ul>
      ) : null}
      {page?.total === 0 && !incomplete && !runsRefreshing && !related.isFetching
        ? <p className="muted small">{t(language, "noStrategyReports")}</p> : null}
      <ReportPager language={language} offset={offset} setOffset={setOffset}
                   page={page} limit={50} fetching={related.isFetching} />
    </>
  );
}

function ReportActions({ report, language }: { report: ReportRevision; language: Language }) {
  const exportReport = useMutation({ mutationFn: researchReportExport });
  const revealExport = useMutation({ mutationFn: () => researchExportReveal() });
  const copyReport = useMutation({ mutationFn: researchReportCopy });
  const { isSuccess, reset } = copyReport;
  useEffect(() => {
    if (!isSuccess) return;
    const timer = window.setTimeout(reset, 1500);
    return () => window.clearTimeout(timer);
  }, [isSuccess, reset]);

  return <>
    <div className="page-head">
      <details className="report-reference">
        <summary>{language === "zh" ? "报告标识与校验值" : "Report ID and digest"}</summary>
        <p><code>{report.id}</code></p>
        <p>SHA-256 <code>{report.sha256}</code></p>
      </details>
      <div className="toolbar">
        <button className="ghost" aria-label={t(language, "copyReport")} disabled={copyReport.isPending}
                onClick={() => copyReport.mutate(report)}>
          {isSuccess ? t(language, "copied") : t(language, "copyReport")}
        </button>
        <button className="ghost" disabled={exportReport.isPending} onClick={() => exportReport.mutate(report)}>
          {exportReport.isPending ? t(language, "loading") : t(language, "exportReport")}
        </button>
        {exportReport.data?.saved && (
          <button className="ghost" onClick={() => revealExport.mutate()}>{t(language, "revealExport")}</button>
        )}
      </div>
    </div>
    {exportReport.data?.saved && (
      <p className="ok-text small" role="status">{t(language, "exportedTo")}: {exportReport.data.path}</p>
    )}
    {exportReport.error && (
      <p className="error small" role="alert">{t(language, "exportFailed")}: {String(exportReport.error)}</p>
    )}
    {copyReport.error && <p className="error small" role="alert">{String(copyReport.error)}</p>}
    {revealExport.error && <p className="error small" role="alert">{String(revealExport.error)}</p>}
  </>;
}
