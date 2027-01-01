import { Fragment, useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { capturesList } from "../../api";
import { t, type Language } from "../../i18n";
import type { Overview, Scope } from "../../marketOverview";
import { useAutoQuery } from "../../refresh";
import { CaptureManagement, captureIdentity, useCaptureManagement } from "./CaptureManagement";
import { CaptureHistory } from "./CaptureHistory";
import { label, product, VenueMark } from "./MarketDirectory";
import { ImportDetails, useLibraryImports } from "./MarketImports";
import { fieldCode, libraryRows, reference, reuseScope, selection, type LibraryRow } from "./libraryData";
import type { Translate } from "./RecordingShared";
import "./library.css";

type Props = {
  language: Language; active: boolean; open: (scope: Scope) => void;
  overview?: Overview; overviewError?: boolean;
};
const pageSize = 12;
const pad = (value: number | bigint) => String(value).padStart(2, "0");

function localTime(ns: string | null) {
  if (ns === null) return "—";
  const stamp = BigInt(ns);
  const ms = stamp < 0n ? (stamp - 999999n) / 1000000n : stamp / 1000000n;
  const date = new Date(Number(ms));
  return <time dateTime={date.toISOString()} title={ns + " ns"}>
    <span>{date.getFullYear()}-{pad(date.getMonth() + 1)}-{pad(date.getDate())}</span>
    <b>{pad(date.getHours())}:{pad(date.getMinutes())}:{pad(date.getSeconds())}</b>
  </time>;
}

function duration({ start, end }: LibraryRow) {
  if (start === null || end === null || BigInt(start) > BigInt(end)) return "—";
  const span = BigInt(end) - BigInt(start);
  if (span && span < 1_000_000_000n) return "< 1 s";
  const seconds = span / 1_000_000_000n;
  return [seconds / 3600n, seconds / 60n % 60n, seconds % 60n].map(pad).join(":");
}

function exception(row: LibraryRow, tr: Translate) {
  const alerts = [];
  if (row.gaps) alerts.push(tr("缺口 ", "Gaps ") + row.gaps);
  if (row.capture?.recording) alerts.push(tr("录制中", "Recording"));
  else if (row.integrity !== "VERIFIED") alerts.push(row.integrity === "INVALID"
    ? tr("校验失败", "Invalid archive") : tr("未核验", "Unverified"));
  if (!row.history && !row.trashed && !selection(row)) alerts.push(tr("未绑定", "Unbound"));
  if (!row.start || !row.end || BigInt(row.start) > BigInt(row.end)) alerts.push(tr("区间未知", "Unknown range"));
  return alerts.join(" · ");
}

function Details({ row, language, open, imports, controls }: Pick<Props, "language" | "open"> & {
  controls: ReturnType<typeof useCaptureManagement>;
  row: LibraryRow; imports: ReturnType<typeof useLibraryImports>;
}) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const [interval, setIntervalMs] = useState<number | null>(null);
  const [view, setView] = useState<"candles" | "records">("candles");
  const [copied, setCopied] = useState<boolean>();
  const { capture, receipt, history, preceding } = row;
  const identity = capture && !row.feed?.subscriptions?.some(s => s.recording && s.capture_id === capture.capture_id)
    ? captureIdentity(capture) : undefined;
  const scope = selection(row);
  const basis = capture ? tr("接收时间", "Receipt time") : history
    ? tr("采集会话时间", "Capture session time") : tr("导入数据时间", "Imported data time");
  const usable = row.integrity === "VERIFIED" && !!scope?.start_ns &&
    (capture?.usable || (receipt?.status === "NORMALIZED" && receipt.usable));
  async function copy() {
    try {
      await navigator.clipboard.writeText(reference(row));
      setCopied(true);
    } catch { setCopied(false); }
  }
  const facts = [
    [tr("来源", "Source"), row.source || receipt?.source],
    [tr("标的", "Instrument"), row.instrument],
    [tr("归档标识", "Archive ID"), row.id],
    [t(language, "importFields"), row.channels.join(" · ")],
    [basis, [row.start, row.end].map(value => value === null ? "—" : value + " ns").join(" → ")],
    [tr("文件完整性", "File integrity"), row.integrity === "INVALID"
      ? tr("校验失败", "Invalid") : t(language, row.integrity === "VERIFIED" ? "verified" : "notVerified")],
    [t(language, "captureGaps"), row.gaps == null ? tr("未知", "Unknown") : String(row.gaps)],
  ];
  if (capture?.environment) facts.push([tr("行情环境", "Feed environment"), capture.environment]);
  if (capture) facts.push([tr("事件数", "Events"), String(capture.events)],
    [tr("占用 / 上限", "Used / limit"), (capture.recorded_bytes ?? "—") + " / " + (capture.limit_bytes ?? "—") + " B"]);
  if (history) facts.push([tr("会话状态", "Session status"), t(language, "captureStatus_" + history.status)],
    [tr("最近行情", "Latest market event"), history.last_market_at_ns != null ? history.last_market_at_ns + " ns" : "—"],
    [t(language, "captureReconnects"), String(history.reconnects ?? "—")],
    [t(language, "individualTrades"), String(history.individual_trades ?? "—")],
    [t(language, "captureAggregated"), String(history.aggregate_trades ?? "—")],
    [t(language, "bookRecords"), String(history.book_records ?? "—")],
    [tr("报价", "Quotes"), String(history.quotes ?? "—")]);
  return <section className="library-details" aria-label={t(language, "captureArchive")}>
    <div className="library-actions">
      <strong>{row.trashed ? t(language, "importTrash") : usable ? tr("已有可回测区间", "Verified backtest interval")
        : tr("尚无可确认的回测区间", "No verified backtest interval")}</strong>
      {scope && <button className="link" data-locate onClick={() => open(scope)}>{tr("查看市场", "View market")} →</button>}
      {!row.trashed && <button className="ghost" onClick={copy}>{tr("复制数据引用", "Copy data reference")}</button>}
      <span role="status">{copied === true ? tr("已复制", "Copied")
        : copied === false ? tr("剪贴板不可用", "Clipboard unavailable") : null}</span>
    </div>
    <dl className="library-facts">{facts.map(([key, value]) =>
      <div key={key}><dt>{key}</dt><dd>{value || "—"}</dd></div>)}</dl>
    {preceding && <p>{tr("与上一段已核验数据之间的空档", "Between verified spans")} · {localTime(preceding.after_ns)} → {localTime(preceding.before_ns)}</p>}
    {!!row.gaps && <p className="warn-text">{tr("区间内有缺口。汇总记录未提供逐段起止时间。",
      "The span contains gaps. The summary does not give their individual bounds.")}</p>}
    {scope && !reuseScope(row) && row.feed?.kind !== "local" &&
      <p className="muted">{tr("无法核实原录制设置。请在市场中重新选择标的、字段和档位。",
        "Recording settings could not be verified. Review the instrument, fields and depth in market setup.")}</p>}
    {capture && identity && <CaptureManagement key={JSON.stringify([identity, row.trashed])}
      row={capture} identity={identity} trashed={!!row.trashed} controls={controls} tr={tr} />}
    {receipt && <ImportDetails key={receipt.revision} row={receipt} language={language} busy={imports.busy} submit={imports.submit} />}
    {history?.error && <p className="error">{history.error}</p>}
    {history?.verified && <CaptureHistory language={language} capture={history} stepMs={interval} view={view}
      onStep={setIntervalMs} onView={setView} />}
  </section>;
}

function searchable(text: string) {
  return text.toLowerCase().replace(/[-_\/\s]/g, "");
}

export function DataLibrary({ language, active, open, overview, overviewError }: Props) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const [market, setMarket] = useState("");
  const [origin, setOrigin] = useState("");
  const [draft, setDraft] = useState("");
  const [page, setPage] = useState(0);
  const [selected, select] = useState<string>();
  const navigate = (index = 0) => { setPage(index); select(undefined); };
  const trashed = origin === "trash";
  const wantHistory = active && (!origin || origin === "history");
  const wantImports = active && (!origin || origin === "import" || trashed);
  const auto = useAutoQuery(wantHistory);
  const history = useQuery({ queryKey: ["captures"], queryFn: capturesList, enabled: wantHistory, retry: false, ...auto });
  const imports = useLibraryImports(wantImports, trashed, draft.trim(), navigate);
  const controls = useCaptureManagement(active, trashed, navigate);
  const trash = trashed ? controls.items : undefined;
  const rows = useMemo(() => !active ? [] : libraryRows(overviewError ? undefined : overview,
    trashed || history.error ? undefined : history.data?.captures, imports.items, trash),
  [active, overviewError, overview, history.error, history.data, imports.items, trash, trashed]);
  if (!active) return null;

  const origins = {
    capture: tr("录制", "Recording"), history: tr("采集会话", "Reader session"),
    import: tr("导入", "Import"), trash: t(language, "importTrash"),
  };
  const marketKey = (row: LibraryRow) => row.feed?.id ?? JSON.stringify([row.venue, row.source]);
  const marketName = (row: LibraryRow) => [row.venue || "—", row.feed && product(row.feed, tr)].filter(Boolean).join(" · ");
  const fields = (row: LibraryRow) => row.channels.map(code =>
    (code === "Bar" ? tr("K 线", "Bars") : code === "CorporateAction" ? tr("公司行动", "Corporate action") :
      code === "CustomObservation" ? tr("自定义观察", "Custom observation") : label(fieldCode(code), tr)) + (code === "DEPTH" && row.depth ? " " + row.depth + tr(" 档", " levels") : "")).join(" · ");
  const inSource = rows.filter(row => trashed ? row.trashed : !row.trashed && (!origin || row.kind === origin));
  const markets = new Map(inSource.map(row => [marketKey(row), marketName(row)]));
  const query = searchable(draft);
  const filtered = inSource.filter(row => {
    if (market && market !== marketKey(row)) return false;
    if (!query || (row.receipt && imports.matches?.has(row.id))) return true;
    return searchable([row.instrument, row.source, marketName(row), row.id, row.question, row.outcome,
      fields(row), ...row.channels, row.receipt?.provider, row.receipt?.symbol, row.receipt?.listing,
      row.receipt?.source, row.history?.key].join(" ")).includes(query);
  });
  const pages = Math.ceil(filtered.length / pageSize);
  const index = Math.max(0, Math.min(page, pages - 1));
  const current = filtered.slice(index * pageSize, (index + 1) * pageSize);
  const loading = controls.loading || (wantHistory && history.isPending) || imports.loading || (!overview && !overviewError && !trashed);
  const incomplete = controls.incomplete || !trashed && (overviewError || overview?.discovery_errors.includes("PUBLIC_FEED_UNAVAILABLE"));
  const reset = () => { setMarket(""); setOrigin(""); setDraft(""); navigate(); };
  return <section className="data-library" aria-label={t(language, "libraryTab")}>
    <div className="library-filters">
      <label className="library-search">
        <svg aria-hidden="true" viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6">
          <circle cx="10" cy="10" r="7" /><path d="M15 15l6 6" />
        </svg>
        <input type="search" value={draft} maxLength={128} placeholder={t(language, "importSearch")}
          aria-label={t(language, "importSearch")} onChange={e => { setDraft(e.target.value); navigate(); }} />
      </label>
      <select aria-label={tr("市场", "Market")} value={market} onChange={e => { setMarket(e.target.value); navigate(); }}>
        <option value="">{tr("全部市场", "All markets")}</option>
        {market && !markets.has(market) && <option value={market}>{tr("当前市场", "Selected market")}</option>}
        {[...markets].sort((a, b) => a[1].localeCompare(b[1])).map(([id, name]) => <option value={id} key={id}>{name}</option>)}
      </select>
      <select aria-label={tr("来源", "Source")} value={origin} disabled={imports.busy || controls.busy}
        onChange={e => { setOrigin(e.target.value); setMarket(""); navigate(); }}>
        <option value="">{tr("全部来源", "All sources")}</option>
        {Object.entries(origins).map(([id, name]) => <option value={id} key={id}>{name}</option>)}
      </select>
      <button className="link" onClick={reset}>{tr("重置", "Reset")}</button>
      <div className="library-summary"><span>{Intl.DateTimeFormat().resolvedOptions().timeZone}</span>
        <span role="status">{loading ? t(language, "loading") : filtered.length.toLocaleString() +
          tr(" 条记录", filtered.length === 1 ? " record" : " records")}</span></div>
    </div>
    {controls.notice && <p role="status">{tr(controls.notice[0], controls.notice[1])}</p>}
    {imports.notice && <p role="status">{t(language, imports.notice)}</p>}
    {incomplete && <p role="alert">{tr("公开录制或行情源信息不完整，请刷新。", "Public recordings or source details may be incomplete. Refresh to retry.")}</p>}
    {wantHistory && history.error && <p role="alert">{tr("无法读取采集会话。", "Could not load Reader sessions.")}</p>}
    {wantHistory && history.data?.warnings.map((warning, i) => <p className="warn-text" key={i}>{warning}</p>)}
    {imports.incomplete && <p role="alert">{tr("部分导入记录无法读取，请刷新。", "Some imports could not be loaded. Refresh to retry.")}</p>}
    {!!current.length && <div className="library-frame"><table className="library-table">
      <thead><tr>{[tr("市场", "Market"), tr("标的", "Instrument"), t(language, "importFields"), tr("开始时间", "Start"),
        tr("结束时间", "End"), tr("来源 / 时长", "Source / span")].map(name => <th scope="col" key={name}>{name}</th>)}
        <th scope="col"><span className="visually-hidden">{tr("操作", "Actions")}</span></th></tr></thead>
      <tbody>{current.map(row => {
        const expanded = row.key === selected;
        const reuse = reuseScope(row);
        const warning = exception(row, tr);
        const display = row.question && row.outcome ? row.question + " · " + row.outcome : row.instrument;
        return <Fragment key={row.key}>
          <tr className="library-row" data-kind={row.kind} data-receipt={row.receipt?.receipt_sha256} data-expanded={expanded}>
            <td><div className="library-market">
              <VenueMark venue={row.venue} />
              <strong>{row.venue || "—"}</strong>
              {row.feed && <small>{product(row.feed, tr)}</small>}
            </div></td>
            <td>
              <button className="library-instrument" aria-expanded={expanded} aria-controls={expanded ? "library-selection" : undefined}
                onClick={() => select(expanded ? undefined : row.key)}>
                {display || t(language, "importUnknownSymbol")}
                <svg aria-hidden="true" width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5"><path d="m3 6 5 5 5-5" /></svg>
              </button>
              {warning && <small className="library-warning">{warning}</small>}
            </td>
            <td>{fields(row) || (row.receipt ? row.receipt.field_count + tr(" 个字段", " fields") : "—")}</td>
            <td data-label={tr("开始", "Start")}>{localTime(row.start)}</td>
            <td data-label={tr("结束", "End")}>{localTime(row.end)}</td>
            <td><small>{origins[row.kind]} · {duration(row)}</small></td>
            <td>{reuse && <button className="ghost" data-reuse onClick={() => open(reuse)}>{tr("沿用设置", "Reuse settings")}</button>}</td>
          </tr>
          {expanded && <tr className="library-expansion"><td id="library-selection" colSpan={7}>
            <Details row={row} open={open} language={language} imports={imports} controls={controls} />
          </td></tr>}
        </Fragment>;
      })}</tbody>
    </table></div>}
    {!current.length && !loading && !incomplete && !imports.incomplete && !(wantHistory && history.error) &&
      <p className="library-empty">{draft || market ? tr("没有匹配的记录", "No matching records")
        : trashed ? t(language, "importTrashEmpty") : tr("暂无记录", "No records yet")}</p>}
    {pages > 1 && <div className="library-pages">
      <button className="ghost" disabled={!index} onClick={() => navigate(index - 1)}>{t(language, "experimentPrevious")}</button>
      <span>{index + 1} / {pages}</span>
      <button className="ghost" disabled={index + 1 >= pages} onClick={() => navigate(index + 1)}>{t(language, "experimentNext")}</button>
    </div>}
    {wantHistory && <details className="capture-sources">
      <summary>{t(language, "captureWhere")}</summary><p>{t(language, "captureSources")}</p>
    </details>}
  </section>;
}
