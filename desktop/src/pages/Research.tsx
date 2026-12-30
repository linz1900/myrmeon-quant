import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { researchRuns } from "../api";
import { RunTable } from "./research/RunTable";
import { ReportPanel } from "./research/ReportPanel";
import { NewBacktest } from "./research/NewBacktest";
import { t, type Language } from "../i18n";

export function ResearchPage({ language }: { language: Language }) {
  const [selected, setSelected] = useState<string | null>(null);
  const [step, setStep] = useState(60_000);
  const [notice, setNotice] = useState<string | null>(null);
  const runs = useQuery({
    queryKey: ["runs"],
    queryFn: () => researchRuns(),
    retry: false,
    refetchInterval: selected ? false : 6000,
  });
  const rows = runs.data?.runs ?? [];

  return (
    <section className="page">
      <div className="page-head">
        <h1>{t(language, "research")}</h1>
        <button className="ghost" onClick={() => runs.refetch()}>
          {t(language, "refresh")}
        </button>
      </div>
      <div className="new-backtest-row">
        <NewBacktest
          language={language}
          onAccepted={(taskId) => {
            setNotice(t(language, "runAccepted"));
            setSelected(taskId);
            runs.refetch();
          }}
          notify={setNotice}
        />
      </div>
      {notice ? (
        <p className="muted small" role="status">
          {notice}
        </p>
      ) : null}
      {runs.isPending ? (
        <p role="status" className="muted">
          {t(language, "loading")}
        </p>
      ) : null}
      {runs.error ? <p className="error">{String(runs.error)}</p> : null}
      {runs.data && rows.length === 0 ? <p className="muted">{t(language, "noRuns")}</p> : null}
      {rows.length > 0 ? <RunTable language={language} runs={rows} onOpen={setSelected} /> : null}
      {selected ? (
        <ReportPanel language={language} taskId={selected} stepMs={step} onStep={setStep} onBack={() => setSelected(null)} />
      ) : null}
    </section>
  );
}
