import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { useAutoQuery, useRefreshVisible } from "../refresh";
import { marketOverview, type Scope } from "../marketOverview";
import { ActiveRecordings, recordingCount } from "./capture/MarketFeeds";
import { MarketDirectory } from "./capture/MarketDirectory";
import { DataLibrary } from "./capture/DataLibrary";
import { t, type Language } from "../i18n";
import "./capture/capture.css";

export function CapturePage({ language, initialLocal }: { language: Language; initialLocal?: boolean }) {
  const [library, setLibrary] = useState(false);
  const [local, setLocal] = useState<string | null>(initialLocal ? "" : null);
  const [scope, setScope] = useState<Scope>();
  const tr = (zh: string, en: string) => language === "zh" ? zh : en;
  const refresh = useRefreshVisible();
  const auto = useAutoQuery(local === null);
  // Only a request to inspect coverage needs a scoped directory. The library
  // and recording forms share the unfiltered list of tasks across sources.
  const target = !library && scope && !scope.channels ? scope : undefined;
  const query = useQuery({
    queryKey: target ? ["market-overview", target] : ["market-overview"],
    queryFn: () => marketOverview(target), retry: false, enabled: local === null, ...auto,
  });
  const data = query.isError ? undefined : query.data;
  const count = recordingCount(data);

  function showLibrary(next: boolean) {
    setLocal(null);
    setLibrary(next);
  }
  function open(next: Scope) {
    setScope({ ...next });
    showLibrary(false);
  }
  function locate() {
    const list = document.getElementById("active-recordings");
    list?.focus({ preventScroll: true });
    list?.scrollIntoView({ block: "center" });
  }

  return <section className="page capture-page">
    <h1 className="visually-hidden">{t(language, "capture")}</h1>
    <div className="tabs capture-nav" role="group" aria-label={t(language, "capture")}>
      {[tr("市场与行情源", "Markets & feeds"), t(language, "libraryTab")].map((label, index) =>
        <button key={index} className={"tab" + (library === !!index ? " on" : "")}
          aria-pressed={library === !!index} onClick={() => showLibrary(!!index)}>{label}</button>)}
      {local === null && <div className="capture-nav-tools">
        {count > 0 && <button type="button" className="capture-count" onClick={locate}>
          <span aria-hidden="true" />{tr("录制中", "Recording")} {count} <span aria-hidden="true">⌄</span>
        </button>}
        <button type="button" className="capture-refresh" onClick={refresh} disabled={query.isFetching}
            title={t(language, "refresh")} aria-label={t(language, "refresh")}>
          <svg width="16" height="16" viewBox="0 0 20 20" aria-hidden="true" fill="none"
              stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
            <path d="M16 8a6.5 6.5 0 1 0 0 5m0-10v5h-5" />
          </svg>
        </button>
      </div>}
    </div>
    <div hidden={library}>
      {local === null && query.isError && <div role="alert" className="error">
        {tr("市场列表读取失败，请刷新重试。", "Could not load markets. Refresh to try again.")}
        {target && <button className="link" onClick={() => setScope(undefined)}>
          {tr("清除选择", "Clear selection")}</button>}
      </div>}
      {local === null && query.isPending && <p role="status">{t(language, "loading")}</p>}
      <MarketDirectory language={language} local={local} onLocal={setLocal} active={!library}
        scope={scope} setScope={setScope} data={data} onCaptures={() => showLibrary(true)} />
    </div>
    <DataLibrary language={language} open={open} active={library} overview={data} overviewError={query.isError} />
    {local === null && <ActiveRecordings language={language} open={open} data={data} />}
  </section>;
}
