import { useEffect, useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import {
  laneHistory, laneInstallations, laneLiveHistory, laneStrategy, laneVersions, lanesList,
  type LaneRecord, type LaneRow, type LaneSection, type SavedInstallation,
} from "../../api";
import { t, type Language } from "../../i18n";
import { useAutoQuery, useRefreshVisible } from "../../refresh";
import { FillsChart, LaneReport, Metric } from "./LaneReport";
import { FundingPage } from "./FundingPage";
import { PaperOperations } from "./PaperOperations";

type Mode = "PAPER" | "LIVE";

const PAPER_SECTIONS: LaneSection[] = ["performance", "positions", "orders", "fills", "decisions"];
const LIVE_SECTIONS: LaneSection[] = ["performance", "positions", "orders", "fills", "decisions"];

function money(value: unknown, digits = 2): string {
  if (value == null || value === "") return "—";
  const parsed = Number(value);
  if (!Number.isFinite(parsed)) return "—";
  return parsed.toLocaleString(undefined, { maximumFractionDigits: digits });
}

function rowData(data: unknown): Record<string, unknown> | null {
  return data && typeof data === "object" && !Array.isArray(data) ? data as Record<string, unknown> : null;
}

function arrayData(data: unknown): Record<string, unknown>[] {
  return Array.isArray(data) ? data.filter((row) => row && typeof row === "object") as Record<string, unknown>[] : [];
}

function stageLabel(stage: string | null | undefined, language: Language): { text: string; running: boolean } {
  if (!stage) return { text: "", running: false };
  const running = ["ACTIVE", "WORKER_READY", "RUNNING"].includes(stage);
  if (running) return { text: t(language, "laneRunning"), running: true };
  if (stage === "STOPPING") return { text: language === "zh" ? "正在停止" : "Stopping", running: false };
  if (stage === "INSTALLED") return { text: language === "zh" ? "已安装" : "Installed", running: false };
  if (stage === "STOPPED") return { text: t(language, "laneStopped"), running: false };
  return { text: stage, running: false };
}

function ResponsibilityView({ lane, language, failed, missing }: {
  lane: LaneRow; language: Language; failed: boolean; missing: string[];
}) {
  const zh = language === "zh";
  const row = lane.responsibilities;
  const [, refresh] = useState(0);
  useEffect(() => {
    if (!row?.fresh) return;
    const timer = setTimeout(() => refresh(n => n + 1), Math.max(0, row.as_of_ms + 3001 - Date.now()));
    return () => clearTimeout(timer);
  }, [row]);
  const time = row && new Date(row.as_of_ms).toLocaleTimeString();
  const fresh = !failed && row?.fresh && Date.now() - row.as_of_ms <= 3000 && Date.now() >= row.as_of_ms;
  const history = missing.length > 0 && (!failed && row?.fresh && row.empty_paper_history && missing.length === 3
    ? <p className="muted">{zh ? `截至 ${time}，模拟通道暂无交易记录。` : `No simulated trades recorded as of ${time}.`}</p>
    : <details className="readonly-strip"><summary>{zh
        ? "暂时无法核对交易历史，请刷新。若仍无记录，请检查日志服务。"
        : "Trading history is unverified. Refresh and check the journal service if it remains unavailable."}</summary>
        {missing.join(" · ")} · HISTORY_DURABLE_PREFIX_UNAVAILABLE</details>);
  if (!row?.fresh || failed) return <><p className="readonly-strip">{zh
    ? "挂单、持仓与结算状态待核对" : "Orders, positions and settlement unverified"}
    {time && (zh ? " · 上次核对 " : " · Last checked ")}{time}</p>{history}</>;
  const flag = (v: boolean | null | undefined) => v == null ? "—" : v ? (zh ? "是" : "Yes") : (zh ? "否" : "No");
  const state = (v?: string) => zh ? (v === "CLEAR" ? "已核清" : v === "PENDING" ? "待处理" : "未知") : v ?? "UNKNOWN";
  return <><details className="readonly-strip">
    <summary>{!fresh && (zh ? `历史快照 ${time} · 刷新以核对当前状态 · ` : `Snapshot at ${time} · Refresh to verify current state · `)}{zh ? "挂单 " : "Open orders "}{row.order_count ?? "—"}
      {" · "}{zh ? "持仓 " : "Positions "}{row.position_count ?? "—"}
      {" · "}{zh ? "待确认成交 " : "Pending fills "}{row.pending_fills ?? "—"}
      {" · "}{zh ? "待结算 " : "Settlement pending "}{flag(row.settlement_pending)}
      {" · "}{zh ? "未核实 " : "Unverified "}{row.unknown_count ?? "—"}
      {" · "}{zh ? "停止发送 " : "Sending stopped "}{flag(row.sending_stopped)}{fresh && " · "}{fresh && time}</summary>
    <p>{zh ? "订单 " : "Orders "}{state(row.orders_state)}
      {" · "}{zh ? "资金与持仓 " : "Funds and positions "}{state(row.economic_state)}
      {" · "}{zh ? "停机持久确认 " : "STOP durable "}{flag(row.stop_durable)}</p>
    <p>{zh ? "停机不会撤单或平仓。先核对挂单、成交、账本及持久化进度，再按授权恢复。" :
      "STOP leaves orders and positions intact. Reconcile obligations and confirm the durable prefix before authorized recovery."}</p>
    <pre style={{ maxHeight: 320, overflow: "auto", whiteSpace: "pre-wrap" }}>{JSON.stringify(row, null, 2)}</pre>
  </details>{history}</>;
}

export function TradingRecords({ language, mode }: { language: Language; mode: Mode }) {
  const [fundingLane, setFundingLane] = useState<string>();
  const [selectedLaneId, setSelectedLaneId] = useState<string | null>(null);
  const [selectedInstallId, setSelectedInstallId] = useState<string | null>(null);
  const [currentStrategy, setCurrentStrategy] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [selectedSection, setSelectedSection] = useState<LaneSection>("performance");
  const [pageOffsets, setPageOffsets] = useState([0]);

  // Lane list only polls while this lane view is mounted (paper/live tab). The record
  // sections below join the same scope: manual refresh and the timer refresh the whole
  // visible lane view, and leaving the tab stops both.
  const lanesAuto = useAutoQuery(true);
  const viewAuto = useAutoQuery(true);
  const refreshVisible = useRefreshVisible();
  const lanes = useQuery({
    queryKey: ["lanes"], queryFn: lanesList, retry: false, ...lanesAuto, meta: {...lanesAuto.meta, economic: true},
  });
  const laneRows = (lanes.data?.lanes ?? []).filter((lane) => lane.mode === mode);
  const filteredLanes = useMemo(() => {
    const needle = search.trim().toLowerCase();
    if (!needle) return laneRows;
    return laneRows.filter((lane) => [lane.lane_id, ...lane.strategies, lane.venue, lane.product, lane.instrument]
      .some((value) => String(value ?? "").toLowerCase().includes(needle)));
  }, [laneRows, search]);
  const activeLane: LaneRow | null = laneRows.find((lane) => lane.lane_id === selectedLaneId) ?? laneRows[0] ?? null;

  const installationsQuery = useQuery({
    queryKey: ["lane-installations", activeLane?.lane_id],
    queryFn: () => laneInstallations(activeLane?.lane_id as string),
    enabled: Boolean(activeLane) && mode === "PAPER",
    retry: false,
    ...viewAuto,
  });
  const zh = language === "zh";
  const installationsUnavailable = mode === "PAPER" && (installationsQuery.isError ||
    (installationsQuery.isSuccess && (!installationsQuery.data?.available || !Array.isArray(installationsQuery.data.installations))));
  const installations: SavedInstallation[] = mode === "PAPER" && !installationsUnavailable
    ? installationsQuery.data?.installations ?? [] : [];
  const installation = mode !== "PAPER" || currentStrategy ? undefined
    : installations.find((row) => row.install_id === selectedInstallId) ?? installations[0];
  const confirmedNoInstallations = Boolean(installationsQuery.data?.available && installations.length === 0);
  const strategyId = mode === "PAPER" && installation ? undefined
    : currentStrategy ?? (mode !== "PAPER" || confirmedNoInstallations || installationsQuery.data?.available === false
      ? activeLane?.strategies[0] : undefined);
  const versionsQuery = useQuery({
    queryKey: ["lane-versions", activeLane?.lane_id, strategyId, mode],
    queryFn: () => laneVersions(activeLane?.lane_id as string, strategyId as string),
    enabled: mode === "PAPER" && Boolean(activeLane && strategyId && !installation),
    retry: false,
    ...viewAuto,
  });
  const sections = installation ? PAPER_SECTIONS : LIVE_SECTIONS;
  const section = sections.includes(selectedSection) ? selectedSection : "performance";
  const pageOffset = pageOffsets[pageOffsets.length - 1];

  const recordQuery = (target: LaneSection, offset = 0, enabled = true) => ({
    queryKey: installation
      ? ["lane-history", installation.install_id, target, offset]
      : mode === "LIVE"
        ? ["lane-live-history", activeLane?.lane_id, target, offset]
        : ["lane-current", activeLane?.lane_id, strategyId, target, offset],
    queryFn: () => installation
      ? laneHistory(installation.install_id, target, offset)
      : mode === "LIVE"
        ? laneLiveHistory(activeLane?.lane_id as string, target, offset)
        : laneStrategy(activeLane?.lane_id as string, strategyId as string, target, offset),
    enabled: enabled && Boolean(installation || (mode === "LIVE" && activeLane) || strategyId),
    retry: false,
    ...viewAuto, meta: {...viewAuto.meta, economic: true},
  });

  const performanceRecord = useQuery(recordQuery("performance"));
  const assetsRecord = useQuery(recordQuery("assets"));
  const fillsRecord = useQuery(recordQuery("fills"));
  const sectionRecord = useQuery(recordQuery(section, pageOffset, section !== "performance"));

  // A disabled query is pending but has no reader. Only an active fetch merits a spinner.
  const sourceLoading = mode === "PAPER" && installationsQuery.isLoading && !currentStrategy;
  const missingSource = mode === "PAPER" && !sourceLoading && !installation && !strategyId;
  const failures: string[] = [];
  const awaitingHistory: string[] = [];
  const versionFailed = mode === "PAPER" && strategyId && (versionsQuery.isError || versionsQuery.data?.available === false);
  if (versionFailed) {
    failures.push([zh ? "策略版本" : "Strategy version", versionsQuery.error?.message ?? versionsQuery.data?.error,
      versionsQuery.data?.detail].filter(Boolean).join(" · "));
  }
  function readRecord(label: string, result: typeof performanceRecord) {
    if (result.isError || (result.isSuccess && (!result.data?.available || result.data.data == null))) {
      if (mode === "PAPER" && !result.isError && result.data?.error === "HISTORY_DURABLE_PREFIX_UNAVAILABLE") {
        awaitingHistory.push(label);
        return undefined;
      }
      failures.push([label, result.error?.message ?? result.data?.error, result.data?.detail].filter(Boolean).join(" · "));
      return undefined;
    }
    return result.data;
  }
  const performanceData = readRecord(t(language, "laneSection_performance"), performanceRecord);
  const assetData = readRecord(t(language, "laneSection_assets"), assetsRecord);
  const fillData = readRecord(t(language, "laneSection_fills"), fillsRecord);
  const performance = rowData(performanceData?.data);
  const assets = rowData(assetData?.data);
  const balances = arrayData(assets?.balances);
  const quote = String(performance?.quote_asset ?? assets?.quote_asset ?? "");
  const cash = balances.find((row) => row.asset === quote)?.free;
  const fills = arrayData(fillData?.data);
  const activeRecord: LaneRecord | undefined = section === "performance" ? performanceData
    : section === "fills" && !pageOffset ? fillData : readRecord(t(language, `laneSection_${section}`), sectionRecord);
  const recordLoading = sourceLoading || (section === "performance" ? performanceRecord.isLoading : sectionRecord.isLoading);
  const installationError = installationsQuery.error?.message ??
    [installationsQuery.data?.error, installationsQuery.data?.detail].filter(Boolean).join(" · ");
  const versionRows = versionFailed ? [] : ((versionsQuery.data?.data as { strategies?: Record<string, unknown>[] } | undefined)?.strategies ?? []);
  const currentVersionRow = versionRows.find((row) => row.strategy_id === strategyId);
  const currentStage = typeof currentVersionRow?.stage === "string" ? currentVersionRow.stage : null;
  const liveView = (activeRecord?.view ?? sectionRecord.data?.view) as Record<string, unknown> | undefined;
  const liveStrategy = typeof liveView?.strategy_id === "string" ? liveView.strategy_id : undefined;
  const liveVersion = typeof liveView?.strategy_version === "string" ? liveView.strategy_version : undefined;
  const selectedStage = installation?.stage ?? (mode === "PAPER" ? currentStage : null);
  const stage = stageLabel(selectedStage, language);
  const title = installation?.strategy_id ?? liveStrategy ?? strategyId ?? activeLane?.lane_id ?? "";
  const version = installation?.strategy_version
    ?? (mode === "LIVE" ? liveVersion : (typeof currentVersionRow?.strategy_version === "string" ? currentVersionRow.strategy_version : ""))
    ?? "";
  const technicalLane = activeLane ? (activeLane as LaneRow & { principal?: string | null }) : null;

  const refresh = refreshVisible;

  const sidebarTitle = mode === "PAPER" ? t(language, "paperSidebarTitle") : t(language, "liveSidebarTitle");
  const sidebarHint = mode === "PAPER" ? t(language, "paperSidebarHint") : t(language, "liveSidebarHint");

  return (
    <div className="trading-layout">
      <aside className="trading-sidebar">
        <div className="trading-sidebar-head">
          <h2>{sidebarTitle}</h2>
          <p className="muted small">{sidebarHint}</p>
          <input type="search" value={search} onChange={(event) => setSearch(event.target.value)}
                 placeholder={t(language, "laneSearch")} aria-label={t(language, "laneSearch")} />
        </div>
        {lanes.isPending ? <p role="status" className="muted small">{t(language, "loading")}</p> : null}
        {lanes.error ? (
          <details className="account-details">
            <summary>{t(language, "laneDiagnostics")}</summary>
            <p className="error">{String(lanes.error)}</p>
          </details>
        ) : null}
        {lanes.data && filteredLanes.length === 0 ? <p className="muted small">{t(language, "noLanes")}</p> : null}
        <div className="lane-list">
          {filteredLanes.map((lane) => (
            <button key={lane.lane_id} type="button"
                    className={`lane-item${activeLane?.lane_id === lane.lane_id ? " on" : ""}`}
                    onClick={() => {
                      setSelectedLaneId(lane.lane_id);
                      setSelectedInstallId(null);
                      setCurrentStrategy(null);
                      setSelectedSection("performance");
                      setPageOffsets([0]);
                    }}>
              <span className={`dot ${lane.mode === "LIVE" ? "dot-live" : "dot-paper"}`} aria-hidden="true" />
              <span className="lane-item-main">
                <strong>{lane.strategies.length ? lane.strategies.join(" · ") : lane.lane_id}</strong>
                <span className="muted small">{[lane.venue, lane.product, lane.instrument].filter(Boolean).join(" · ") || lane.lane_id}</span>
              </span>
              <span className={`badge ${lane.mode === "LIVE" ? "badge-live" : "badge-paper"}`}>{lane.mode}</span>
            </button>
          ))}
        </div>
      </aside>

      <section className="trading-main">
        {!activeLane ? (
          <p className="muted">{t(language, "pickLane")}</p>
        ) : (
          <>
            <div className="trading-head">
              <div>
                <h2>
                  {title}
                  {version ? <span className="strategy-version">{version}</span> : null}
                  <span className={`badge ${mode === "LIVE" ? "badge-live" : "badge-paper"}`}>{mode}</span>
                  {stage.text ? <span className={`run-state ${stage.running ? "on" : ""}`}><span className="dot" aria-hidden="true" />{stage.text}</span> : null}
                </h2>
                <p className="muted small">
                  {[activeLane.venue, activeLane.product, activeLane.instrument].filter(Boolean).join(" · ")}
                  {activeLane.account ? ` · ${activeLane.account}` : ""}
                </p>
              </div>
              <div className="trading-actions">
                {mode === "PAPER" ? (
                  <PaperOperations key={JSON.stringify([activeLane.lane_id, title, installation?.install_id])} language={language}
                                   stage={selectedStage}
                                   fundingOpen={fundingLane === activeLane.lane_id}
                                   toggleFunding={() => setFundingLane(id => id === activeLane.lane_id ? undefined : activeLane.lane_id)} laneId={activeLane.lane_id}
                                   strategyId={installation?.strategy_id ?? strategyId ?? activeLane.strategies[0] ?? null}
                                   onChanged={refreshVisible} />
                ) : null}
                <button className="ghost" onClick={refresh}>{t(language, "refresh")}</button>
              </div>
            </div>
            {mode === "PAPER" && fundingLane === activeLane.lane_id &&
              <FundingPage key={activeLane.lane_id} language={language}
                scope={{environment:"paper",account_id:activeLane.lane_id}}
                strategyId={installation?.strategy_id ?? strategyId ?? undefined}/>}
            <ResponsibilityView key={JSON.stringify([mode,activeLane.lane_id,activeLane.account])} missing={awaitingHistory} lane={activeLane} language={language} failed={lanes.isError} />
            {mode === "LIVE" ? <p className="readonly-strip">{t(language, "liveRecordsReadOnly")}</p> : null}
            {installationsUnavailable && <div role="alert" className="warn-block">
              {zh ? "无法读取模拟安装记录，请检查研究目录和通道读取权限后刷新。"
                : "Cannot read paper installations. Check the research catalog and lane read access, then refresh."}
              {installationError && <div className="small">{installationError}</div>}
            </div>}
            {missingSource && <p className="muted" role="status">
              {activeLane.strategies.length === 0
                ? (zh ? "当前通道没有可读取的策略或历史安装记录。请核对策略安装后刷新。" :
                  "No readable strategy or saved installation for this lane. Verify the installation and refresh.")
                : (zh ? "请选择策略查看当前服务记录。" : "Select a strategy to read current service records.")}
            </p>}
            {failures.length > 0 && <div role="alert" className="warn-block">
              {zh ? "以下记录读取失败，请检查服务和读取权限后刷新。" :
                "Could not read these records. Check the service and read access, then refresh."}
              {failures.map((failure) => <div key={failure} className="small">{failure}</div>)}
            </div>}
            <div className="kpi-grid">
              <Metric label={t(language, "kpiCash")} value={assetsRecord.isLoading ? "…" : cash == null ? "—" : `${money(cash, 2)} ${quote}`} />
              <Metric label={t(language, "kpiNetPnl")} value={performanceRecord.isLoading ? "…" : performance?.net_realized_pnl == null ? "—" : `${money(performance.net_realized_pnl, 2)} ${quote}`}
                      tone={Number(performance?.net_realized_pnl) < 0 ? "lane-warn" : ""} />
              <Metric label={t(language, "kpiFills")} value={performanceRecord.isLoading ? "…" : money(rowData(performance?.execution_metrics)?.fills, 0)} />
              <Metric label={t(language, "kpiFees")} value={performanceRecord.isLoading ? "…" : performance?.fees_paid == null ? "—" : `${money(performance.fees_paid, 4)} ${quote}`} />
            </div>
            {mode === "PAPER" && installations.length > 0 ? (
              <div className="source-row">
                <label htmlFor="record-source">{t(language, "laneHistory")}</label>
                <select id="record-source" value={currentStrategy ? "current" : installation?.install_id ?? "current"}
                        onChange={(event) => {
                          if (event.target.value === "current") {
                            setCurrentStrategy(activeLane.strategies[0] ?? null);
                            setSelectedInstallId(null);
                          } else {
                            setSelectedInstallId(event.target.value);
                            setCurrentStrategy(null);
                          }
                          setPageOffsets([0]);
                        }}>
                  <option value="current" disabled={!activeLane.strategies.length}>{t(language, "laneRealtime")}</option>
                  {installations.map((row) => (
                    <option key={row.install_id} value={row.install_id}>
                      {[row.strategy_id, row.strategy_version, row.stage].filter(Boolean).join(" · ")}
                    </option>
                  ))}
                </select>
              </div>
            ) : null}
            {!installation && activeLane.strategies.length > 1 && !currentStrategy ? (
              <p className="muted small">{t(language, "lanePickSavedRun")}</p>
            ) : null}
            {!installation && (strategyId || (missingSource && activeLane.strategies.length)) ? (
              <div className="toolbar strategy-chips">
                {activeLane.strategies.map((strategy) => (
                  <button key={strategy} className={currentStrategy === strategy ? "ghost on" : "ghost"}
                          onClick={() => { setCurrentStrategy(strategy); setPageOffsets([0]); }}>{strategy}</button>
                ))}
              </div>
            ) : null}
            <div className="tabs sub-tabs" role="tablist" aria-label={mode === "LIVE" ? t(language, "tabLive") : t(language, "tabPaper")}>
              {sections.map((value) => (
                <button key={value} role="tab" aria-selected={section === value}
                        className={section === value ? "tab on" : "tab"}
                        onClick={() => { setSelectedSection(value); setPageOffsets([0]); }}>
                  {t(language, `laneSection_${value}`)}
                </button>
              ))}
            </div>
            {activeRecord?.available ? (
              section === "performance" ? (
                <>
                  <p className="muted small">
                    {t(language, activeRecord.source === "journal" ? "laneJournal"
                      : activeRecord.source === "worker_trace" ? "laneWorkerTrace" : "laneRealtime")}
                    {installation?.stage ? ` · ${installation.stage}` : ""}
                  </p>
                  <div className="performance-overview">
                    <div className="performance-chart">
                      {fillsRecord.isLoading ? <p className="muted small">{t(language, "loading")}</p>
                        : !fillData ? <p className="muted small">{t(language, "laneRecordsUnavailable")}</p>
                        : fills.length >= 2 ? <FillsChart fills={fills} /> : <p className="muted small">{t(language, "laneNoChart")}</p>}
                    </div>
                    <div className="performance-key">
                      <h4>{t(language, "laneKeyMetrics")}</h4>
                      <dl>
                        <div><dt>{t(language, "laneNetPnl")}</dt><dd>{money(performance?.net_realized_pnl, 2)}</dd></div>
                        <div><dt>{t(language, "laneGrossPnl")}</dt><dd>{money(performance?.gross_realized_pnl, 2)}</dd></div>
                        <div><dt>{t(language, "laneFees")}</dt><dd>{money(performance?.fees_paid, 4)}</dd></div>
                        <div><dt>{t(language, "laneBought")}</dt><dd>{money(performance?.lifetime_bought, 2)}</dd></div>
                        <div><dt>{t(language, "laneSold")}</dt><dd>{money(performance?.lifetime_sold, 2)}</dd></div>
                        <div><dt>{t(language, "laneOrders")}</dt><dd>{money(rowData(performance?.execution_metrics)?.orders, 0)}</dd></div>
                      </dl>
                      <details className="account-details">
                        <summary>{t(language, "laneRawJson")}</summary>
                        <pre className="diag small">{JSON.stringify(activeRecord.view ?? activeRecord.data, null, 2)}</pre>
                      </details>
                    </div>
                  </div>
                </>
              ) : (
                <>
                  <p className="muted small">
                    {t(language, activeRecord.source === "journal" ? "laneJournal"
                      : activeRecord.source === "worker_trace" ? "laneWorkerTrace" : "laneRealtime")}
                    {installation?.stage ? ` · ${installation.stage}` : ""}
                  </p>
                  <LaneReport key={activeLane.lane_id+title+pageOffset} language={language} section={section} data={activeRecord.data}
                              view={activeRecord.view} />
                  {(installation || mode === "LIVE") && (pageOffsets.length > 1 || activeRecord.next_offset != null) ? (
                    <div className="toolbar">
                      <button className="ghost" disabled={pageOffsets.length < 2}
                              onClick={() => setPageOffsets((offsets) => offsets.slice(0, -1))}>{t(language, "lanePrevPage")}</button>
                      <button className="ghost" disabled={activeRecord.next_offset == null}
                              onClick={() => {
                                const next = activeRecord.next_offset;
                                if (next != null) setPageOffsets((offsets) => [...offsets, next]);
                              }}>{t(language, "laneNextPage")}</button>
                    </div>
                  ) : null}
                </>
              )
            ) : recordLoading ? (
              <p role="status" className="muted">{t(language, "loading")}</p>
            ) : !missingSource && !failures.length && !awaitingHistory.length ? (
              <p className="muted">{t(language, "laneRecordsUnavailable")}</p>
            ) : null}
            <details className="account-details trading-technical">
              <summary>{t(language, "laneTechnicalInfo")}</summary>
              <p className="mono small">{activeLane.lane_id}</p>
              {technicalLane?.principal ? <p className="mono small">{technicalLane.principal}</p> : null}
              <p className="muted small">{t(language, "laneFilesHint")}</p>
              <ul className="path-list small">
                {activeLane.files.map((file) => (
                  <li key={file.name}><code>{file.name}</code> · {file.bytes} B</li>
                ))}
              </ul>
            </details>
          </>
        )}
      </section>
    </div>
  );
}
