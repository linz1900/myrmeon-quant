import { useEffect, useMemo, useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { useQuery } from "@tanstack/react-query";
import {
  researchExportReveal, researchReportCopy, researchReportExport, researchReportMd, researchReports, researchRuns, researchStrategies,
  type ReportRow, type StrategyRow,
} from "../api";
import { useAutoQuery, useRefreshVisible } from "../refresh";
import { ExperimentList, ReportLinks } from "./research/Experiments";
import { ReportPanel } from "./research/ReportPanel";
import { NewBacktest } from "./research/NewBacktest";
import { MarkdownView } from "../components/Markdown";
import { TradingRecords } from "./lane/TradingRecords";
import { ManualLive } from "./lane/ManualLive";
import { t, type Language } from "../i18n";
import type { ManualLivePage, StrategyTab } from "../workbenchRoute";

type Tab = StrategyTab;

function utc(ns: number | string | null | undefined): string {
  if (!ns) return "—";
  const value = typeof ns === "string" ? Number(ns) : ns;
  if (!Number.isFinite(value)) return "—";
  return new Date(value / 1e6).toISOString().replace("T", " ").slice(0, 19);
}

function strategyVersions(rows: StrategyRow[], strategyId: string): StrategyRow[] {
  return rows
    .filter((row) => row.strategy_id === strategyId)
    .sort((a, b) => String(b.strategy_version ?? "").localeCompare(String(a.strategy_version ?? "")));
}

export function StrategyCenterPage({ language, initialTab = "strategies", initialLivePage }: {
  language: Language;
  initialTab?: StrategyTab;
  initialLivePage?: ManualLivePage;
}) {
  const [tab, setTab] = useState<Tab>(initialTab);
  const [fundingTarget, setFundingTarget] = useState<string>();
  const [selectedStrategy, setSelectedStrategy] = useState<string | null>(null);
  const [selectedRun, setSelectedRun] = useState<string | null>(null);
  const [reportId, setReportId] = useState<string | null>(null);
  const [experiment, setExperiment] = useState<string | null>(null);
  const [pin, setPin] = useState<string>();
  const [copied, setCopied] = useState(false);
  const [step, setStep] = useState(60_000);
  const [notice, setNotice] = useState<string | null>(null);

  // Each query joins the current view only on the tab that shows it, so manual refresh and
  // the timer share one scope: the visible tab plus any selected run/report.
  const strategiesAuto = useAutoQuery(tab === "strategies");
  const strategies = useQuery({ queryKey: ["strategies"], queryFn: researchStrategies, retry: false, ...strategiesAuto });
  const runsAuto = useAutoQuery(tab === "strategies" && !!selectedStrategy);
  const runs = useQuery({
    queryKey: ["runs", "strategy", selectedStrategy], queryFn: () => researchRuns(selectedStrategy!),
    enabled: tab === "strategies" && !!selectedStrategy, retry: false,
    ...runsAuto,
  });
  const reportsAuto = useAutoQuery(tab === "reports");
  const reports = useQuery({ queryKey: ["reports"], queryFn: researchReports, retry: false, ...reportsAuto });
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

  const activeVersions = selectedStrategy ? strategyVersions(strategyRows, selectedStrategy) : [];
  const strategyRuns = selectedStrategy
    ? runRows.filter((row) => row.strategy_id === selectedStrategy)
    : [];
  const strategyReports = selectedStrategy
    ? reportRows.filter((row) => row.strategy_id === selectedStrategy
        || strategyRuns.some((run) => row.task_ids.includes(run.task_id)))
    : [];
  const exportReport = useMutation({
    mutationFn: (id: string) => researchReportExport(id),
    onSuccess: (result) => setNotice(`${t(language, "exportedTo")}: ${result.path}`),
    onError: (error) => setNotice(`${t(language, "exportFailed")}: ${String(error)}`),
  });
  const revealExport = useMutation({ mutationFn: () => researchExportReveal() });
  const copyReport = useMutation({
    mutationFn: (id: string) => researchReportCopy(id),
    onSuccess: () => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    },
  });
  const reportDetailAuto = useAutoQuery(Boolean(reportId));
  const reportDetail = useQuery({
    queryKey: ["report-md", reportId, pin],
    queryFn: () => researchReportMd(reportId as string, pin),
    enabled: Boolean(reportId),
    retry: false,
    ...reportDetailAuto,
  });

  const openRun = (taskId: string) => {
    setExperiment(null);
    setSelectedRun(taskId);
    setTab("experiments");
  };

  return (
    <section className="page">
      {tab !== "paper" && tab !== "live" ? (
        <div className="page-head">
          <h1>{t(language, "strategies")}</h1>
          <button className="ghost" onClick={refreshVisible}>
            {t(language, "refresh")}
          </button>
        </div>
      ) : null}
      <div className="tabs" role="tablist" aria-label={t(language, "strategies")}>
        {(["strategies", "experiments", "reports", "paper", "live"] as Tab[]).map((name) => (
          <button key={name} role="tab" aria-selected={tab === name} className={tab === name ? "tab on" : "tab"}
                  onClick={() => { if (tab !== name) setFundingTarget(undefined); setTab(name); }}>
            {t(language, name === "strategies" ? "tabStrategies" : name === "experiments" ? "tabExperiments"
              : name === "reports" ? "tabReports" : name === "paper" ? "tabPaper" : "tabLive")}
          </button>
        ))}
      </div>

      {tab === "strategies" ? (
        <div className="split">
          <div className="split-list">
            {strategies.isPending ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
            {strategies.error ? <p className="error">{String(strategies.error)}</p> : null}
            {strategies.data && grouped.length === 0 ? <p className="muted">{t(language, "noStrategies")}</p> : null}
            {grouped.length ? (
              <table>
                <caption className="visually-hidden">{t(language, "strategies")}</caption>
                <thead>
                  <tr>
                    <th scope="col">strategy</th>
                    <th scope="col">{t(language, "latestVersion")}</th>
                    <th scope="col">{t(language, "versions")}</th>
                  </tr>
                </thead>
                <tbody>
                  {grouped.map(([id, versions]) => (
                    <tr key={id} className={selectedStrategy === id ? "selected" : ""}
                        onClick={() => { setSelectedStrategy(id); setSelectedRun(null); setReportId(null); }}>
                      <td>{id}</td>
                      <td className="mono">{versions[0]?.strategy_version ?? "—"}</td>
                      <td className="mono">{versions.length}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
          </div>
          <div className="split-detail">
            {!selectedStrategy ? (
              <p className="muted small">{t(language, "pickStrategy")}</p>
            ) : (
              <>
                <div className="toolbar">
                  <h3>{selectedStrategy}</h3>
                  <button onClick={() => { setFundingTarget(selectedStrategy); setTab("live"); }}>
                    {language === "zh" ? "给策略分配资金" : "Allocate funds to strategy"}
                  </button>
                </div>
                <p className="muted small">{t(language, "strategyLifecycleHint")}</p>
                <h4>{t(language, "versionHistory")}</h4>
                <div className="table-wrap">
                  <table>
                    <thead>
                      <tr>
                        <th scope="col">version</th>
                        <th scope="col">manifest</th>
                        <th scope="col">created</th>
                      </tr>
                    </thead>
                    <tbody>
                      {activeVersions.map((row) => (
                        <tr key={`${row.strategy_version}-${row.manifest_digest}`}>
                          <td className="mono">{row.strategy_version ?? "—"}</td>
                          <td className="mono">{String(row.manifest_digest ?? "").slice(0, 16)}…</td>
                          <td className="mono">{utc(row.created_at_ns)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                <h4>{t(language, "relatedRuns")}</h4>
                {strategyRuns.length ? (
                  <div className="table-wrap">
                    <table>
                      <thead>
                        <tr><th scope="col">{t(language, "runIdentifier")}</th><th scope="col">state</th><th scope="col">outcome</th><th scope="col" /></tr>
                      </thead>
                      <tbody>
                        {strategyRuns.map((row) => (
                          <tr key={row.task_id}>
                            <td className="mono">{row.task_id}</td>
                            <td>{row.state}</td>
                            <td>{row.outcome_status ?? "—"}</td>
                            <td><button className="ghost" onClick={() => openRun(row.task_id)}>{t(language, "open")}</button></td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                ) : <p className="muted small">{t(language, "noStrategyRuns")}</p>}
                <h4>{t(language, "analysisReports")}</h4>
                {strategyReports.length ? (
                  <ul className="report-list">
                    {strategyReports.map((row) => (
                      <li key={row.id}>
                        <button className="link" onClick={() => { setPin(undefined); setReportId(row.id); setTab("reports"); }}>{row.title}</button>
                        <span className="muted small"> · {row.created_at ?? utc(row.modified_at_ns)}</span>
                      </li>
                    ))}
                  </ul>
                ) : <p className="muted small">{t(language, "noStrategyReports")}</p>}
                <h4>{t(language, "runRecords")}</h4>
                <p className="muted small">{t(language, "runRecordsHint")}</p>
              </>
            )}
          </div>
        </div>
      ) : null}

      {tab === "experiments" ? (
        <>
          <div className="new-backtest-row">
            <NewBacktest
              language={language}
              onAccepted={(taskId) => { setNotice(t(language, "runAccepted")); openRun(taskId); refreshVisible(); }}
              notify={setNotice}
            />
          </div>
          {notice ? <p className="muted small" role="status">{notice}</p> : null}
          <ExperimentList language={language} selected={experiment} onRun={openRun}
            onSelect={(id) => { setSelectedRun(null); setExperiment(id); }}
            onReport={(id, digest) => { setPin(digest); setReportId(id); setTab("reports"); }} />
          <p className="muted small">{t(language, "independentRunsHint")}</p>
          {selectedRun ? (
            <ReportPanel key={selectedRun} language={language} taskId={selectedRun} stepMs={step} onStep={setStep} onBack={() => setSelectedRun(null)} />
          ) : null}
        </>
      ) : null}

      {tab === "paper" ? <TradingRecords language={language} mode="PAPER" /> : null}
      {tab === "live" ? <ManualLive language={language} initialPage={fundingTarget ? "funding" : initialLivePage} fundingTarget={fundingTarget} /> : null}

      {tab === "reports" ? (
        <div className="split">
          <div className="split-list">
            {reports.isPending ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
            {reports.error ? <p className="error">{String(reports.error)}</p> : null}
            {reports.data && reportRows.length === 0 ? <p className="muted">{t(language, "noReports")}</p> : null}
            {reportRows.length ? (
              <ul className="report-list">
                {reportRows.map((row: ReportRow) => (
                  <li key={row.id} className={reportId === row.id ? "on" : ""}>
                    <button className="link" onClick={() => { setPin(undefined); setReportId(row.id); }}>{row.title}</button>
                    <p className="muted small">
                      {[row.strategy_id, row.market, row.created_at].filter(Boolean).join(" · ") || row.id}
                    </p>
                  </li>
                ))}
              </ul>
            ) : null}
          </div>
          <div className="split-detail">
            {!reportId ? <p className="muted small">{t(language, "pickReport")}</p> : null}
            {reportDetail.isPending && reportId ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
            {reportDetail.error ? <p className="error">{String(reportDetail.error)}</p> : null}
            {reportDetail.data ? (
              <>
                <div className="page-head">
                  <p className="muted small mono">{reportDetail.data.id}</p>
                  <div className="toolbar">
                    <button className="ghost" aria-label={t(language, "copyReport")}
                            disabled={copyReport.isPending}
                            onClick={() => copyReport.mutate(reportDetail.data!.id)}>
                      {copied ? t(language, "copied") : t(language, "copyReport")}
                    </button>
                    <button className="ghost" disabled={exportReport.isPending}
                            onClick={() => exportReport.mutate(reportDetail.data!.id)}>
                      {exportReport.isPending ? t(language, "loading") : t(language, "exportReport")}
                    </button>
                    {exportReport.data?.saved ? (
                      <button className="ghost" onClick={() => revealExport.mutate()}>
                        {t(language, "revealExport")}
                      </button>
                    ) : null}
                  </div>
                </div>
                {exportReport.data?.saved ? (
                  <p className="ok-text small">{`${t(language, "exportedTo")}: ${exportReport.data.path}`}</p>
                ) : null}
                {exportReport.error ? (
                  <p className="error small">{`${t(language, "exportFailed")}: ${String(exportReport.error)}`}</p>
                ) : null}
                <ReportLinks key={reportDetail.data.id} id={reportDetail.data.id} language={language} onRun={openRun}
                  tasks={reportRows.find((row) => row.id === reportId)?.task_ids ?? []}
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
