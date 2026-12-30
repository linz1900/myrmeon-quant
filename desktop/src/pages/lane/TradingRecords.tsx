import { percent } from "./fundingReturns";
import { money, realizedCosts, recordFees } from "./recordAmounts";
import { useEffect, useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import {
  laneHistory, laneInstallations, laneLiveRecords, laneStrategy, laneVersions, lanesList,
  type LaneRecord, type LaneRow, type LaneSection, type SavedInstallation,
} from "../../api";
import { t, type Language } from "../../i18n";
import { useAutoQuery, useRefreshVisible } from "../../refresh";
import { FillsChart, LaneReport, Metric } from "./LaneReport";
import { FundingPage } from "./FundingPage";
import { installationLabel, instanceLabels } from "./contractLabels";
import { PaperOperations } from "./PaperOperations";
import { LaneFaultPanel } from "./LaneFaultPanel";
import "./TradingRecords.css";

type Mode = "PAPER" | "LIVE";

const PAPER_SECTIONS: LaneSection[] = ["performance", "positions", "orders", "fills", "decisions"];
const LIVE_SECTIONS: LaneSection[] = ["performance", "positions", "orders", "fills", "decisions"];

function rowData(data: unknown): Record<string, unknown> | null {
  return data && typeof data === "object" && !Array.isArray(data) ? data as Record<string, unknown> : null;
}

function arrayData(data: unknown): Record<string, unknown>[] {
  return Array.isArray(data) ? data.filter((row) => row && typeof row === "object") as Record<string, unknown>[] : [];
}

function stoppedBookHint(data: unknown, strategyId: string | undefined, zh: boolean): string | null {
  const book = rowData(rowData(data)?.book_recovery);
  if (!strategyId || book?.schema !== "myrmeon-paper-book-recovery/1" || book.strategy_id !== strategyId ||
      book.sending_stopped !== true || book.economic_restore_complete !== false) return null;
  const stopped = zh ? "账户恢复核对尚未完成，已停止发单。" : "Order submission is stopped while the account is being reconciled.";
  const head = book.economic_sequence;
  if (typeof head !== "number" || !Number.isSafeInteger(head) || head < 0 || book.journal_durable !== head) {
    return stopped + (zh ? "账本记录待确认。" : " The ledger is awaiting confirmation.");
  }
  const count = book.order_count;
  const orders = typeof count === "number" && Number.isSafeInteger(count) && count > 0
    ? (zh ? `该策略账本有 ${count} 笔待处理订单。`
      : ` This strategy book has ${count} pending order${count === 1 ? "" : "s"}.`) : "";
  const held = arrayData(book.reserved).flatMap(({ asset, amount }) =>
    typeof asset === "string" && asset && typeof amount === "string" && /^\d+(?:\.\d+)?$/.test(amount)
      ? [`${amount} ${asset}`] : []);
  const reserved = held.length ? (zh ? `该账本冻结 ${held.join("、")}。` : ` This book has ${held.join(", ")} reserved.`) : "";
  return stopped + orders + reserved;
}

function stoppedRecoveryHint(row: Record<string, unknown> | undefined, zh: boolean): string | null {
  if (row?.stage !== "STOPPED") return null;
  const report = rowData(row.receipt_recovery);
  if (report?.schema !== "myrmeon-paper-receipt-recovery/1" || report.status !== "BLOCKED") return null;
  switch (report.reason) {
    case "RESUME_CONFIRMATION_UNVERIFIED":
      return zh ? "上次恢复是否完成尚未核实，策略保持停止。"
        : "The previous resume could not be confirmed. The strategy remains stopped.";
    case "DURABLE_INPUT_AHEAD_OF_CHECKPOINT":
    case "ACCEPTED_DECISION_AHEAD_OF_CHECKPOINT":
      return zh ? "已留存的记录超出了策略保存的进度。请核对最后收到的回执。"
        : "Retained records extend beyond the saved strategy state. Check the last receipt the strategy received.";
    default:
      return zh ? "无法确认策略收到的最后一条回执。请先核对原始记录。"
        : "The last receipt received by the strategy is unconfirmed. Check the original records first.";
  }
}

function stageLabel(stage: string | null | undefined, language: Language): { text: string; running: boolean } {
  if (!stage) return { text: "", running: false };
  const running = ["ACTIVE", "WORKER_READY", "RUNNING"].includes(stage);
  if (running) return { text: t(language, "laneRunning"), running: true };
  if (stage === "PAUSING") return { text: language === "zh" ? "等待暂停检查点" : "Awaiting pause checkpoint", running: false };
  if (stage === "PAUSED") return { text: language === "zh" ? "已暂停" : "Paused", running: false };
  if (stage === "RESUMING_PAUSE") return { text: language === "zh" ? "正在核验恢复" : "Verifying resume", running: false };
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
    ? <p className="muted">{zh ? `截至 ${time}，暂无模拟交易记录。` : `No paper trades recorded as of ${time}.`}</p>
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

export function TradingRecords({ language, mode, liveAccount }: { language: Language; mode: Mode; liveAccount?: string | null }) {
  const [fundingLane, setFundingLane] = useState<string>();
  const [selectedLaneId, setSelectedLaneId] = useState<string | null>(null);
  const [paperSource, setPaperSource] = useState<{ lane: string; installId?: string; strategy?: string }>();
  const [search, setSearch] = useState("");
  const [selectedSection, setSelectedSection] = useState<LaneSection>("performance");
  const [paging, setPaging] = useState<{ identity: string | null; offsets: number[] }>({ identity: null, offsets: [0] });

  // Lane list only polls while this lane view is mounted (paper/live tab). The record
  // sections below join the same scope: manual refresh and the timer refresh the whole
  // visible lane view, and leaving the tab stops both.
  const lanesAuto = useAutoQuery(true);
  const viewAuto = useAutoQuery(true);
  const refreshVisible = useRefreshVisible();
  const lanes = useQuery({
    queryKey: ["lanes"], queryFn: lanesList, retry: false, ...lanesAuto, meta: {...lanesAuto.meta, economic: true},
  });
  const laneRows = mode === "LIVE" && lanes.isError ? [] : (lanes.data?.lanes ?? []).filter(
    (lane) => lane.mode === mode && (mode !== "LIVE" || !liveAccount || lane.account === liveAccount),
  );
  const zh = language === "zh";
  const laneInstances = instanceLabels(laneRows, lane => lane.lane_id,
    lane => JSON.stringify([lane.account, lane.strategies, lane.venue, lane.product, lane.instrument]), zh);
  const missingStrategy = zh ? "策略未记录" : "Strategy not recorded";
  const missingAccount = zh ? "账户未记录" : "Account not recorded";
  const filteredLanes = useMemo(() => {
    const needle = search.trim().toLowerCase();
    if (!needle) return laneRows;
    return laneRows.filter((lane) => [lane.account, lane.lane_id, ...lane.strategies, lane.venue, lane.product, lane.instrument]
      .some((value) => String(value ?? "").toLowerCase().includes(needle)));
  }, [laneRows, search]);
  const activeLane: LaneRow | null = laneRows.find((lane) => lane.lane_id === selectedLaneId) ?? laneRows[0] ?? null;

  // A directory name can be reused by another account, principal or generation.
  // Ignore the previous selection immediately, even while its replacement loads.
  const laneIdentity = activeLane ? JSON.stringify([
    mode, activeLane.lane_id, activeLane.principal, activeLane.generation, activeLane.account,
    activeLane.venue, activeLane.product, activeLane.instrument, activeLane.strategies,
  ]) : "";
  const source = paperSource?.lane === laneIdentity ? paperSource : undefined;
  const currentStrategy = source?.strategy;
  const installationsQuery = useQuery({
    queryKey: ["lane-installations", laneIdentity],
    queryFn: () => laneInstallations(activeLane?.lane_id as string),
    enabled: Boolean(activeLane) && mode === "PAPER",
    retry: false,
    ...viewAuto,
  });
  const installationsUnavailable = mode === "PAPER" && (installationsQuery.isError ||
    (installationsQuery.isSuccess && (!installationsQuery.data?.available || !Array.isArray(installationsQuery.data.installations))));
  const installations: SavedInstallation[] = mode === "PAPER" && !installationsUnavailable
    ? installationsQuery.data?.installations ?? [] : [];
  const installInstances = instanceLabels(installations, row => row.install_id, installationLabel, zh);
  const installation = mode !== "PAPER" || currentStrategy ? undefined
    : installations.find((row) => row.install_id === source?.installId) ?? installations[0];
  const confirmedNoInstallations = Boolean(installationsQuery.data?.available && installations.length === 0);
  const strategyId = mode === "LIVE" ? activeLane?.strategies[0] : installation ? undefined
    : currentStrategy ?? (confirmedNoInstallations || installationsQuery.data?.available === false
      ? activeLane?.strategies[0] : undefined);
  const versionsQuery = useQuery({
    queryKey: ["lane-versions", laneIdentity, strategyId],
    queryFn: () => laneVersions(activeLane?.lane_id as string, strategyId as string),
    enabled: mode === "PAPER" && Boolean(activeLane && strategyId && !installation),
    retry: false,
    ...viewAuto,
  });
  const sections = installation ? PAPER_SECTIONS : LIVE_SECTIONS;
  const section = sections.includes(selectedSection) ? selectedSection : "performance";
  const liveIdentity = mode === "LIVE" && activeLane ? laneIdentity : null;
  const recordIdentity = JSON.stringify([laneIdentity, installation?.install_id, strategyId]);
  const pageOffsets = paging.identity === recordIdentity ? paging.offsets : [0];
  const setPageOffsets = (offsets: number[]) => setPaging({ identity: recordIdentity, offsets });
  const pageOffset = pageOffsets[pageOffsets.length - 1];

  const liveRecords = useQuery({
    queryKey: ["lane-live-records", liveIdentity, section, pageOffset],
    queryFn: async () => {
      if (!activeLane) throw new Error("LANE_REQUEST_INVALID");
      const records = await laneLiveRecords(activeLane.lane_id, section, pageOffset);
      if (records.available) {
        // The lane may have changed between listing it and starting the verified read.
        for (const record of [records.performance, records.assets, records.fills, records.selected]) {
          const view = rowData(record?.view);
          if (!record?.available || record.data == null || view?.lane_id !== activeLane.lane_id
              || view.account !== activeLane.account) throw new Error("HISTORY_REPLY_IDENTITY_MISMATCH");
        }
      }
      return records;
    },
    enabled: liveIdentity !== null,
    gcTime: 0,
    retry: false,
    ...viewAuto, meta: {...viewAuto.meta, economic: true},
  });

  const recordQuery = (target: LaneSection, offset = 0, enabled = true) => ({
    queryKey: [installation ? "lane-history" : "lane-current", recordIdentity, target, offset],
    queryFn: () => installation
      ? laneHistory(installation.install_id, target, offset)
      : laneStrategy(activeLane?.lane_id as string, strategyId as string, target, offset),
    enabled: mode === "PAPER" && enabled && Boolean(installation || strategyId),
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
  // A failed background refresh can leave the previous data in the query cache.
  const live = mode === "LIVE" && liveRecords.isSuccess && liveRecords.data.available ? liveRecords.data : undefined;
  if (mode === "LIVE" && activeLane) {
    if (liveRecords.isError) failures.push(liveRecords.error.message);
    else if (liveRecords.isSuccess && !liveRecords.data.available) {
      failures.push([liveRecords.data.error, liveRecords.data.detail].filter(Boolean).join(" · "));
    }
  }
  const performanceData = mode === "LIVE" ? live?.performance : readRecord(t(language, "laneSection_performance"), performanceRecord);
  const assetData = mode === "LIVE" ? live?.assets : readRecord(t(language, "laneSection_assets"), assetsRecord);
  const fillData = mode === "LIVE" ? live?.fills : readRecord(t(language, "laneSection_fills"), fillsRecord);
  const performance = rowData(performanceData?.data);
  const assets = rowData(assetData?.data);
  const balances = arrayData(assets?.balances);
  const quote = String(performance?.quote_asset ?? assets?.quote_asset ?? "");
  const cash = balances.find((row) => row.asset === quote)?.free;
  const fees = recordFees(performance, quote, zh);
  const costs = realizedCosts(performance);
  const fills = arrayData(fillData?.data);
  const activeRecord: LaneRecord | undefined = mode === "LIVE" ? live?.selected : section === "performance" ? performanceData
    : section === "fills" && !pageOffset ? fillData : readRecord(t(language, `laneSection_${section}`), sectionRecord);
  const performanceLoading = mode === "LIVE" ? liveRecords.isLoading : performanceRecord.isLoading;
  const assetsLoading = mode === "LIVE" ? liveRecords.isLoading : assetsRecord.isLoading;
  const fillsLoading = mode === "LIVE" ? liveRecords.isLoading : fillsRecord.isLoading;
  const recordLoading = mode === "LIVE" ? liveRecords.isLoading
    : sourceLoading || (section === "performance" ? performanceRecord.isLoading : sectionRecord.isLoading);
  const installationError = installationsQuery.error?.message ??
    [installationsQuery.data?.error, installationsQuery.data?.detail].filter(Boolean).join(" · ");
  const versionRows = versionFailed ? [] : ((versionsQuery.data?.data as { strategies?: Record<string, unknown>[] } | undefined)?.strategies ?? []);
  const currentVersionRow = versionRows.find((row) => row.strategy_id === strategyId);
  const currentStage = typeof currentVersionRow?.stage === "string" ? currentVersionRow.stage : null;
  const liveView = (activeRecord?.view ?? (mode === "PAPER" ? sectionRecord.data?.view : undefined)) as Record<string, unknown> | undefined;
  const liveStrategy = typeof liveView?.strategy_id === "string" ? liveView.strategy_id : undefined;
  const liveVersion = typeof liveView?.strategy_version === "string" ? liveView.strategy_version : undefined;
  const selectedStage = installation?.stage ?? (mode === "PAPER" ? currentStage : null);
  const recoveryHint = mode === "PAPER" && currentVersionRow && !installation && !lanes.isError
    ? [stoppedBookHint(versionsQuery.data?.data, strategyId, zh), stoppedRecoveryHint(currentVersionRow, zh)]
      .filter(Boolean).join(zh ? "" : " ") || null : null;
  const stage = installation?.current === false
    ? { text: zh ? "历史安装实例" : "Archived installation", running: false }
    : stageLabel(selectedStage, language);
  const managed = installation ?? installations.find(row => row.current && row.strategy_id === strategyId);
  const orderScope = rowData(live?.fills.view)?.order_scope;
  const displayedStrategy = mode === "PAPER" ? installation?.strategy_id ?? strategyId
    : orderScope === "LIVE_MANUAL_BOOK" ? (zh ? "手动分账" : "Manual book") : liveStrategy;
  const version = installation?.strategy_version
    ?? (mode === "LIVE" ? liveVersion : (typeof currentVersionRow?.strategy_version === "string" ? currentVersionRow.strategy_version : ""))
    ?? "";
  const technicalLane = activeLane ? (activeLane as LaneRow & { principal?: string | null }) : null;

  const refresh = refreshVisible;

  const sidebarTitle = mode === "PAPER" ? t(language, "paperSidebarTitle") : t(language, "liveSidebarTitle");

  return (
    <div className="trading-layout records-workspace">
      <aside className="trading-sidebar">
        <div className="trading-sidebar-head">
          <h2>{sidebarTitle}</h2>
          <label className="records-search">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true">
              <circle cx="10.5" cy="10.5" r="7.5" /><path d="m16 16 5 5" />
            </svg>
            <input type="search" value={search} onChange={(event) => setSearch(event.target.value)}
                   placeholder={t(language, "laneSearch")} aria-label={t(language, "laneSearch")} />
          </label>
        </div>
        {lanes.isPending ? <p role="status" className="muted small">{t(language, "loading")}</p> : null}
        {lanes.error ? (
          <details className="account-details">
            <summary>{t(language, "laneDiagnostics")}</summary>
            <p className="error">{String(lanes.error)}</p>
          </details>
        ) : null}
        {laneRows.length > 0 && filteredLanes.length === 0 ? <p className="muted small" role="status">
          {zh ? "没有匹配的记录，请换个关键词。" : "No matches. Try a different search."}
        </p> : null}
        <div className="lane-list">
          {filteredLanes.map((lane) => (
            <button key={lane.lane_id} type="button"
                    aria-pressed={activeLane?.lane_id === lane.lane_id}
                    className={`lane-item${activeLane?.lane_id === lane.lane_id ? " on" : ""}`}
                    onClick={() => {
                      setSelectedLaneId(lane.lane_id);
                      setPaperSource(undefined);
                      setSelectedSection("performance");
                      setPageOffsets([0]);
                    }}>
              <span className={`dot ${lane.mode === "LIVE" ? "dot-live" : "dot-paper"}`} aria-hidden="true" />
              <span className="lane-item-main">
                <strong>{lane.strategies.join(" · ") || missingStrategy}</strong>
                <span className="small" style={{ overflowWrap: "anywhere" }}>{[lane.account || missingAccount, laneInstances.get(lane.lane_id)].filter(Boolean).join(" · ")}</span>
                <span className="muted small">{[lane.venue, lane.product, lane.instrument].filter(Boolean).join(" · ")}</span>
              </span>
              <span className={`badge ${lane.mode === "LIVE" ? "badge-live" : "badge-paper"}`}>{lane.mode}</span>
            </button>
          ))}
        </div>
      </aside>

      <section className="trading-main">
        {!activeLane ? (
          <div className="records-empty">
            {lanes.isPending ? null : lanes.isError ? (
              <p className="error">{zh ? "无法加载交易记录，请查看诊断信息。" : "Could not load trading records. Check diagnostics."}</p>
            ) : <>
              <svg width="32" height="32" viewBox="0 0 32 32" fill="none" stroke="currentColor" strokeWidth="1.6"
                   strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <rect x="5" y="4" width="22" height="24" rx="3" />
                <path d="M5 11h22M12 11v17M16 17h6m-6 5h4" />
              </svg>
              <h3>{mode === "PAPER"
                ? (zh ? "暂无可查看的模拟策略" : "No paper strategies to display")
                : (zh ? "暂无可查看的实盘策略" : "No live strategies to display")}</h3>
              <p>{mode === "LIVE" && liveAccount
                ? (zh ? "当前账户没有可查看的实盘记录。可在上方切换账户。" : "No live records for this account. Switch accounts above.")
                : (zh ? "在命令行运行 prepare 后，这里会自动显示只读运行记录。"
                  : "Read-only records appear here after you run the prepare command.")}</p>
            </>}
          </div>
        ) : (
          <>
            <div className="trading-head">
              <div>
                <h2>
                  {displayedStrategy || missingStrategy}
                  {version ? <span className="strategy-version">{version}</span> : null}
                  <span className={`badge ${mode === "LIVE" ? "badge-live" : "badge-paper"}`}>{mode}</span>
                  {stage.text ? <span className={`run-state ${stage.running ? "on" : ""}`}><span className="dot" aria-hidden="true" />{stage.text}</span> : null}
                </h2>
                <p className="muted small">
                  {[activeLane.account || missingAccount, laneInstances.get(activeLane.lane_id),
                    activeLane.venue, activeLane.product, activeLane.instrument].filter(Boolean).join(" · ")}
                </p>
              </div>
              <div className="trading-actions">
                {mode === "PAPER" ? (
                  <PaperOperations key={recordIdentity} language={language}
                                   stage={selectedStage} recoveryHint={recoveryHint} installation={managed}
                                   fundingOpen={fundingLane === laneIdentity}
                                   toggleFunding={() => setFundingLane(id => id === laneIdentity ? undefined : laneIdentity)} laneId={activeLane.lane_id}
                                   strategyId={installation?.strategy_id ?? strategyId ?? activeLane.strategies[0] ?? null}
                                   onChanged={refreshVisible} />
                ) : null}
                <button className="ghost" onClick={refresh}>{t(language, "refresh")}</button>
              </div>
            </div>
            {recoveryHint && <div className="warn-block" role="status">{recoveryHint}</div>}
            {mode === "PAPER" && fundingLane === laneIdentity &&
              <FundingPage key={laneIdentity} language={language}
                scope={{environment:"paper",account_id:activeLane.lane_id}}
                strategyId={installation?.strategy_id ?? strategyId ?? undefined}/>}
            <ResponsibilityView key={JSON.stringify([mode,activeLane.lane_id,activeLane.account])} missing={awaitingHistory} lane={activeLane} language={language} failed={lanes.isError} />
            {!lanes.isError && <LaneFaultPanel
              key={JSON.stringify(["faults", mode, activeLane.lane_id, activeLane.account, activeLane.principal, activeLane.generation])}
              laneId={activeLane.lane_id} language={language} />}
            {mode === "LIVE" ? <p className="readonly-strip">{t(language, "liveRecordsReadOnly")}</p> : null}
            {installationsUnavailable && <div role="alert" className="warn-block">
              {zh ? "无法读取模拟策略的安装记录。请检查研究目录和通道读取权限后刷新。"
                : "Could not load paper strategy installations. Check the research catalog and lane read access, then refresh."}
              {installationError && <div className="small">{installationError}</div>}
            </div>}
            {missingSource && <p className="muted" role="status">
              {activeLane.strategies.length === 0
                ? (zh ? "无法读取策略或安装记录。请检查策略安装后刷新。" :
                  "No strategy or installation records are available. Check the installation and refresh.")
                : (zh ? "选择策略查看当前运行记录。" : "Select a strategy to view its current run.")}
            </p>}
            {failures.length > 0 && <div role="alert" className="warn-block">
              {zh ? "以下记录读取失败，请检查服务和读取权限后刷新。" :
                "Could not read these records. Check the service and read access, then refresh."}
              {failures.map((failure) => <div key={failure} className="small">{failure}</div>)}
            </div>}
            <div className="kpi-grid">
              <Metric label={t(language, "kpiCash")} value={assetsLoading ? "…" : cash == null ? "—" : `${money(cash)} ${quote}`} />
              <Metric label={t(language, "kpiNetPnl")} value={performanceLoading ? "…" : performance?.net_realized_pnl == null ? "—" : `${money(performance.net_realized_pnl)} ${quote}`}
                      tone={Number(performance?.net_realized_pnl) < 0 ? "lane-warn" : ""} />
              <Metric label={t(language, "kpiFills")} value={performanceLoading ? "…" : money(rowData(performance?.execution_metrics)?.fills)} />
              <Metric label={zh ? "已付手续费" : "Fees paid"} value={performanceLoading ? "…" : fees.paid}
                      note={fees.pending ? (zh ? "待结算手续费 " : "Pending fees ") + fees.pending : undefined} />
            </div>
            {fees.status && <p role="status" className="small lane-warn">{fees.status}</p>}
            {mode === "PAPER" && installations.length > 0 ? (
              <div className="source-row">
                <label htmlFor="record-source">{t(language, "laneHistory")}</label>
                <select id="record-source" value={currentStrategy ? "current" : installation?.install_id ?? "current"}
                        onChange={(event) => {
                          if (event.target.value === "current") {
                            setPaperSource({lane: laneIdentity, strategy: activeLane.strategies[0]});
                          } else {
                            setPaperSource({lane: laneIdentity, installId: event.target.value});
                          }
                          setPageOffsets([0]);
                        }}>
                  <option value="current" disabled={!activeLane.strategies.length}>{t(language, "laneRealtime")}</option>
                  {installations.map((row) => (
                    <option key={row.install_id} value={row.install_id}>
                      {[installationLabel(row) || missingStrategy, installInstances.get(row.install_id)].filter(Boolean).join(" · ")}
                    </option>
                  ))}
                </select>
              </div>
            ) : null}
            {mode === "PAPER" && !installation && activeLane.strategies.length > 1 && !currentStrategy ? (
              <p className="muted small">{t(language, "lanePickSavedRun")}</p>
            ) : null}
            {mode === "PAPER" && !installation && (strategyId || (missingSource && activeLane.strategies.length)) ? (
              <div className="toolbar strategy-chips">
                {activeLane.strategies.map((strategy) => (
                  <button key={strategy} className={currentStrategy === strategy ? "ghost on" : "ghost"}
                          onClick={() => { setPaperSource({lane: laneIdentity, strategy}); setPageOffsets([0]); }}>{strategy}</button>
                ))}
              </div>
            ) : null}
            <div className="tabs sub-tabs" role="tablist" aria-label={mode === "LIVE" ? t(language, "tabLive") : t(language, "tabPaper")}>
              {sections.filter(value => mode === "PAPER" || value !== "decisions" || orderScope === "LIVE_STRATEGY").map((value) => (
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
                      {fillsLoading ? <p className="muted small">{t(language, "loading")}</p>
                        : !fillData ? <p className="muted small">{t(language, "laneRecordsUnavailable")}</p>
                        : fills.length >= 2 ? <FillsChart fills={fills} language={language} /> : <p className="muted small">{t(language, "laneNoChart")}</p>}
                    </div>
                    <div className="performance-key">
                      <h4>{t(language, "laneKeyMetrics")}</h4>
                      <dl>
                        <div><dt>{t(language, "laneNetPnl")}</dt><dd>{money(performance?.net_realized_pnl)}</dd></div>
                        {performance?.closed_entry_cost != null && <div>
                          <dt>{language === "zh" ? "已平仓持仓回报率 · FIFO 费前" : "Closed return · FIFO before fees"}</dt>
                          <dd>{percent(performance.gross_realized_pnl, performance.closed_entry_cost)}</dd>
                        </div>}
                        <div><dt>{t(language, "laneGrossPnl")}</dt><dd>{money(performance?.gross_realized_pnl)}</dd></div>
                        <div><dt>{zh ? "已实现手续费" : "Fees on closed units"}</dt><dd>{costs.fees}</dd></div>
                        {costs.native && <div><dt>{zh ? "已实现手续费原币明细" : "Closed fees by asset"}</dt><dd>{costs.native}</dd></div>}
                        {costs.funding && <div><dt>{zh ? "已结算资金费（收支）" : "Settled funding cash flow"}</dt><dd>{costs.funding}</dd></div>}
                        <div><dt>{zh ? "已付手续费（含未平仓部分）" : "Fees paid incl. open positions"}</dt><dd>{fees.paid}</dd></div>
                        {fees.pending && <div><dt>{zh ? "待结算手续费" : "Pending fees"}</dt><dd>{fees.pending}</dd></div>}
                        <div><dt>{t(language, "laneBought")}</dt><dd>{money(performance?.lifetime_bought)}</dd></div>
                        <div><dt>{t(language, "laneSold")}</dt><dd>{money(performance?.lifetime_sold)}</dd></div>
                        <div><dt>{t(language, "laneOrders")}</dt><dd>{money(rowData(performance?.execution_metrics)?.orders)}</dd></div>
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
                  <LaneReport key={recordIdentity+pageOffset} language={language} section={section} data={activeRecord.data}
                              view={activeRecord.view} />
                  {(installation || mode === "LIVE") && (pageOffsets.length > 1 || activeRecord.next_offset != null) ? (
                    <div className="toolbar">
                      <button className="ghost" disabled={pageOffsets.length < 2}
                              onClick={() => setPageOffsets(pageOffsets.slice(0, -1))}>{t(language, "lanePrevPage")}</button>
                      <button className="ghost" disabled={activeRecord.next_offset == null}
                              onClick={() => {
                                const next = activeRecord.next_offset;
                                if (next != null) setPageOffsets([...pageOffsets, next]);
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
              <p className="mono small">{zh ? "通道编号" : "Lane ID"} · {activeLane.lane_id}</p>
              {installation && <p className="mono small">{zh ? "安装编号" : "Installation ID"} · {installation.install_id}</p>}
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
