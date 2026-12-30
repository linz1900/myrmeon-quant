import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { capturesList } from "../api";
import { useAutoQuery, useRefreshVisible } from "../refresh";
import type { Scope } from "../marketOverview";
import { PublicCaptures } from "./capture/MarketFeeds";
import { MarketDirectory } from "./capture/MarketDirectory";
import { CaptureCard } from "./capture/CaptureCard";
import { MarketImports } from "./capture/MarketImports";
import { CaptureHistory } from "./capture/CaptureHistory";
import { t, type Language } from "../i18n";
import "./capture/capture.css";

function CaptureSources({ language }: { language: Language }) {
  return (
    <details className="capture-sources">
      <summary>{t(language, "captureWhere")}</summary>
      <p>{t(language, "captureSources")}</p>
    </details>
  );
}

const tabs = ["overviewTab", "sourcesTab", "libraryTab"] as const;

export function CapturePage({ language, initialLocal }: { language: Language; initialLocal?: boolean }) {
  const [tab, setTab] = useState<typeof tabs[number]>("overviewTab");
  const [local, setLocal] = useState<string | null>(initialLocal ? "" : null);
  const [scope, setScope] = useState<Scope>();
  function open(scope: Scope) {
    setScope(scope);
    setLocal(null);
    setTab("overviewTab");
  }
  const [filter, setFilter] = useState("all");
  const [search, setSearch] = useState("");
  const records = tab === "libraryTab" && filter !== "importsTab";
  const query = search.trim().toLowerCase();
  const [selected, setSelected] = useState<string | null>(null);
  const [interval, setIntervalMs] = useState<number | null>(null);
  const [view, setView] = useState<"candles" | "records">("candles");
  // Only the capture list reads capture folders.
  const auto = useAutoQuery(records);
  const client = useQueryClient();
  const refreshVisible = useRefreshVisible();
  const list = useQuery({
    queryKey: ["captures"],
    queryFn: capturesList,
    enabled: records,
    ...auto,
  });
  const captures = (list.data?.captures ?? []).filter(row =>
    [row.instrument, row.venue, row.feed, row.capture_id].join(" ").toLowerCase().includes(query));
  const empty = list.data && captures.length === 0 && !list.error;

  return (
    <section className="page capture-page">
      <div className="page-head">
        <h1 className="visually-hidden">{t(language, "capture")}</h1>
        <div className="tabs" role="group" aria-label={t(language, "capture")}>
          {tabs.map(key => (
            <button key={key} className={tab === key ? "tab on" : "tab"}
              aria-pressed={tab === key} onClick={() => { setLocal(null); setTab(key); }}>{t(language, key)}</button>
          ))}
        </div>
        {local === null && <button className="ghost capture-refresh" onClick={() => {
          refreshVisible();
          if (tab === "libraryTab") void client.invalidateQueries({ queryKey: ["imports"] });
        }}>
          <svg width="16" height="16" viewBox="0 0 20 20" aria-hidden="true" fill="none"
            stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
            <path d="M16 8a6.5 6.5 0 1 0 0 5m0-10v5h-5" />
          </svg>
          {t(language, "refresh")}
        </button>}
      </div>
      {tab === "overviewTab" || tab === "sourcesTab"
        ? <MarketDirectory language={language} sources={tab === "sourcesTab"} local={local} onLocal={setLocal}
            scope={scope} setScope={setScope} onCaptures={() => { setSearch(""); setFilter("capturesTab"); setTab("libraryTab"); }}
            onTab={isSource => setTab(isSource ? "sourcesTab" : "overviewTab")} />
        : <>
        <div className="import-tools">
          <label className="market-search">
            <input type="search" maxLength={128} value={search} aria-label={t(language,"importSearch")}
              placeholder={t(language,"importSearch")} onChange={e => setSearch(e.currentTarget.value)} />
          </label>
          <div className="segmented">
            {["all","capturesTab","importsTab"].map(id => <button key={id} aria-pressed={filter === id}
              onClick={() => setFilter(id)}>{id === "all" ? (language === "zh" ? "全部" : "All") : t(language,id)}</button>)}
          </div>
        </div>
        {records && <>
        <PublicCaptures query={query} language={language} open={open} onSources={() => setTab("sourcesTab")} empty={!!empty} />
        {list.isPending ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
        {list.error ? <p className="error">{String(list.error)}</p> : null}
        {(list.data?.warnings ?? []).map((warning) => (
          <p className="warn-text" key={warning}>{warning}</p>
        ))}
        {captures.length > 0 && (
          <div className="capture-list">
            {captures.map((capture) => {
              const active = capture.key === selected;
              return (
                <div className="capture-item" key={capture.key}>
                  <CaptureCard language={language} capture={capture} active={active}
                    onOpen={() => setSelected(active ? null : capture.key)} />
                  {active && (
                    <CaptureHistory language={language} capture={capture} stepMs={interval} view={view}
                      onStep={setIntervalMs} onView={setView} />
                  )}
                </div>
              );
            })}
          </div>
        )}
        {!empty && !list.isPending && <CaptureSources language={language} />}
        </>}
        {filter !== "capturesTab" && <MarketImports draft={search.trim()} language={language} open={open} />}
      </>}
    </section>
  );
}
