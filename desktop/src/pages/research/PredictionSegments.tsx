import { useState } from "react";
import { experimentRequest } from "../../api";
import { t, utc, type Language } from "../../i18n";

type Segment = {
  clock: string; retrieved_at_ns?: string; market_id: string; outcome: string; segment_key?: string; status: string; reason?: string;
  start_ns?: string; end_ns?: string; channels?: Record<string, number>;
  duration_ns?: string; trade_identity?: {unverified?: number};
};
type CaptureWindow = {reason?: string; exit_code?: number; outcomes?: {
  outcome: string; status: string; reason?: string; reader_exit?: number;
  recording_duration_ns?: string; usable_duration_ns?: string; exclusion_counts?: Record<string, number>
}[]};
type Coverage = { state: string; segments?: Segment[]; next_offset?: number; captures?: string[]; windows?: CaptureWindow[] };
export type Selection = {
  datasets: {alias: string; dataset_id: string; sha256: string}[];
  source_bindings: {instrument: string; channel: string}[];
  window: {start_ns: string; end_ns: string; warmup_start_ns?: string};
  send_delay_ns: string;
  coverage: {
    common: {start_ns: string; end_ns: string} | null; trade_identity: string; issues: string[];
    warmup_start_ns: string;
    sources: {alias: string; channel: string; start_ns: string; end_ns: string; status: string}[];
    points: Record<string, {at_ns: string; last_book_ns?: string; book: string; inside_common_interval: boolean}>;
  };
  segment: Segment;
};

export function CoveragePreview({data, language}: {data: Selection; language: Language}) {
  const {common, sources, trade_identity, points, issues, warmup_start_ns} = data.coverage;
  const zh = language === "zh";
  return <div className="panel" role="status">
    <strong>{data.segment.market_id} · {data.segment.outcome} · {data.segment.status} · TRADE {trade_identity}</strong>
    <p>{zh ? "共同观测范围" : "Common observation bounds"} (ns) {common ? common.start_ns + " – " + common.end_ns : "∅"}</p>
    <p>{zh ? "预热" : "Warmup"} [{warmup_start_ns}, {data.window.start_ns}) · send_delay_ns {data.send_delay_ns}</p>
    {sources.map(s => <div key={s.alias}>{s.alias} · {s.channel} · {s.start_ns ?? "—"} – {s.end_ns ?? "—"} · {s.status}</div>)}
    {Object.entries(points).map(([key, point]) => <p key={key}>{key} {point.at_ns} · {point.book} ·
      {zh ? " 最近盘口 " : " Latest book "}{point.last_book_ns ?? "—"} {!point.inside_common_interval && "OUTSIDE_COMMON_INTERVAL"}</p>)}
    <p>{zh ? "仅核对可见盘口和来源时间范围，信号是否触发、深度与成交以原生回放为准。" :
      "Checks visible books and source bounds only. Replay determines actual signals, depth and fills."}</p>
    {!!issues.length && <p className="error">{issues.join(" · ")}</p>}
  </div>;
}

export function PredictionSegments({language, disabled, invalidate, onSelect}: {
  language: Language;
  disabled: boolean;
  invalidate: () => () => boolean;
  onSelect: (data: Selection) => void;
}) {
  const [form, setForm] = useState({capture_id: "", market: "", outcome: "", seconds: "900", depth: "1", start_ns: "", end_ns: ""});
  const [coverage, setCoverage] = useState<Coverage>();
  const [probe, setProbe] = useState({warmup_start_ns: "", signal_ns: "", send_delay_ns: "0", freshness_ns: "0"});
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  async function request(action: "record" | "segments" | "select", key?: string, offset = 0) {
    const current = action === "select" ? invalidate() : () => true;
    setBusy(true);
    setError("");
    const {capture_id, market, outcome, seconds, depth, start_ns, end_ns} = form;
    try {
      if (action === "select") {
        const timing = Object.fromEntries(Object.entries({...probe, start_ns, end_ns}).filter(([, v]) => v !== ""));
        const selected = await experimentRequest<Selection>("select", {capture_id, segment_key: key, ...timing});
        if (!current()) return;
        if (selected.segment.status === "SNAPSHOT_ONLY" && (
          selected.datasets.length !== 1 || selected.source_bindings.length !== 1 ||
          selected.source_bindings[0].channel !== "BOOK_SNAPSHOT" ||
          !/^[0-9a-f]{64}$/.test(selected.datasets[0].sha256)
        )) {
          throw new Error(language === "zh" ? "独立快照回放要求单个具有校验和的 Polymarket 盘口快照投影。"
            : "independent snapshot Replay requires one checksum-pinned Polymarket book snapshot projection");
        }
        onSelect({...selected, send_delay_ns: probe.send_delay_ns || "0"});
      } else {
        const input = action === "record"
          ? {capture_id, market, ...(outcome && {outcome}), seconds: Number(seconds), depth: Number(depth)}
          : {offset, ...(capture_id && {capture_id}), ...(/^\d+$/.test(market) && {market_id: market}),
             ...(outcome && {outcome}), ...(start_ns && {start_ns}), ...(end_ns && {end_ns})};
        setCoverage(await experimentRequest<Coverage>(action, input));
      }
    } catch (reason) {
      if (current()) setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  return <details onChangeCapture={invalidate}>
    <summary>{t(language, "segmentTitle")}</summary>
    <p>{t(language, "segmentHelp")}</p>
    <div className="grid-3">{Object.entries(form).map(([key, value]) =>
      <label className="field" key={key}>{key}
        <input disabled={busy || disabled} value={value} onChange={event => {setCoverage(undefined); setForm({...form, [key]: event.target.value});}} />
      </label>)}</div>
    <div className="toolbar">
      <button disabled={busy || disabled || !form.capture_id || !form.market} onClick={() => request("record")}>{t(language, "segmentRecord")}</button>
      <button disabled={busy || disabled} onClick={() => request("segments")}>{t(language, "segmentLoad")}</button>
      {coverage?.state}
      {coverage?.captures?.map(id => <button key={id} disabled={busy || disabled} onClick={() => {invalidate(); setForm({...form, capture_id: id}); setCoverage(undefined);}}>{id}</button>)}
    </div>
    {error && <p className="error">{error}</p>}
    {coverage?.windows?.map((item, i) => <div key={i}>
      {item.reason} {item.exit_code != null && "exit " + item.exit_code}
      {item.outcomes?.map((o, j) => <p key={j}>{o.outcome} · {o.status} {o.reason} · reader {o.reader_exit ?? "—"}
        · {language === "zh" ? "录制 / 可用" : "Recorded / usable"} (ns) {o.recording_duration_ns ?? "—"} / {o.usable_duration_ns ?? "—"}
        · {JSON.stringify(o.exclusion_counts)}</p>)}
    </div>)}
    {!!coverage?.segments?.length && <>
      <p>{language === "zh" ? "选择片段前可填写窗口与信号探测时刻，留空使用片段范围和窗口起点。单位为纳秒。连续盘口 freshness_ns 为 0 时，非零延迟可能导致 NO_FRESH_EXECUTION_BOOK。独立快照只能在可见时刻匹配。" :
        "Set the window and signal probe before selecting. Defaults to segment bounds and window start. All times in ns. Continuous books with freshness_ns 0 and delay may cause NO_FRESH_EXECUTION_BOOK. Independent snapshots match only at visibility."}</p>
      <div className="grid-3">{Object.entries(probe).map(([key, value]) =>
        <label key={key} className="field">{key}<input disabled={busy || disabled} value={value} onChange={e => setProbe({...probe, [key]: e.target.value})}/></label>)}</div>
    </>}
    {coverage?.segments?.map((row, index) => <p key={row.segment_key ?? index}>
      {row.market_id} · {row.outcome} · {row.clock} {row.retrieved_at_ns && ("(" + t(language, "downloadTime") + " " + utc(row.retrieved_at_ns) + " UTC)")} · {utc(row.start_ns)} – {utc(row.end_ns)} UTC · {row.status} {row.reason} {JSON.stringify(row.channels)}
      {row.duration_ns != null && " · " + row.duration_ns + " ns"} {!!row.trade_identity?.unverified && "TRADE PARTIAL"}
      {row.status === "SNAPSHOT_ONLY" && <span>{language === "zh"
        ? " 独立快照只在可见时刻有效。仅支持单个具有校验和的 Polymarket 盘口快照投影，不能据此推断收益。"
        : " Independent snapshots match only at visibility. Replay requires one checksum-pinned Polymarket book snapshot projection. A single point cannot establish a return."}</span>}
      {row.segment_key && ["REPLAYABLE", "SNAPSHOT_ONLY"].includes(row.status) &&
        <button disabled={busy || disabled} onClick={() => request("select", row.segment_key)}>{t(language, "segmentChoose")}</button>}
    </p>)}
    {coverage?.next_offset && <button disabled={busy || disabled} onClick={() => request("segments", undefined, coverage.next_offset)}>{t(language, "experimentNext")}</button>}
  </details>;
}
