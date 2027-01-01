import { useEffect, useRef, useState } from "react";
import { sameStream, type Dataset, type Feed, type Overview, type Scope, type Subscription } from "../../marketOverview";
import type { Language } from "../../i18n";
import { useRefreshSettings } from "../../refresh";
import { describeInstrument, feedLabel, issue, Latest, streamKey, type Translate, useStreamAction } from "./RecordingShared";

type Task = { feed: Feed; state: Subscription };
type Props = { data?: Overview; language: Language; open: (scope: Scope) => void };

function taskId(state: Subscription) {
  return "recording-" + (state.capture_id || JSON.stringify(streamKey(state)));
}

export function locateRecording(state: Subscription) {
  window.setTimeout(() => {
    const row = document.getElementById(taskId(state)) ?? document.getElementById("active-recordings");
    row?.focus({ preventScroll: true });
    row?.scrollIntoView({ block: "center" });
  });
}

export function recordingCount(data?: Overview) {
  return data?.sources.reduce((n, f) => n + (f.subscriptions ?? []).filter(s => s.recording).length, 0) ?? 0;
}

function fields(state: Subscription, tr: Translate) {
  return state.channels.map(code => feedLabel(code, tr)).join(" · ")
    + (state.channels.includes("DEPTH") ? " · " + state.depth + tr(" 档", " levels") : "");
}

function description({ feed, state }: Task, tr: Translate) {
  const product = feed.id === "adapter:binance-usdm-perp"
    ? tr("USD-M 永续", "USD-M perpetuals") : feedLabel(feed.product, tr);
  return [feed.venue, product, describeInstrument(feed, state.instrument)].join(" · ");
}

function localTime(ns: string | number | null | undefined, language: Language) {
  if (!ns) return "—";
  return new Date(Number(BigInt(ns) / 1_000_000n)).toLocaleString(language === "zh" ? "zh-CN" : "en-GB", {
    hourCycle: "h23", timeZoneName: "short",
  });
}

function ageLabel(ms: number | undefined, tr: Translate) {
  if (ms == null || ms < 0) return tr("最近接收时间未知", "Last receipt unknown");
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return seconds + tr(" 秒前", " s ago");
  if (seconds < 3600) return Math.floor(seconds / 60) + tr(" 分钟前", " min ago");
  return Math.floor(seconds / 3600) + tr(" 小时前", " h ago");
}

function ObserverStop({ state, tr }: { state: Subscription; tr: Translate }) {
  const { change, busy, run } = useStreamAction(state);
  return <>
    <button type="button" className="ghost" data-action="STOP" disabled={busy} onClick={() => run("STOP")}>
      {feedLabel("STOP", tr)}</button>
    {change.isError && <p className="recording-warning">{issue((change.error as {code?: string})?.code, tr)}</p>}
  </>;
}

function RecordingRow({ task, archive, language, tr, now, open, stop }: {
  task: Task; archive?: Dataset; language: Language; tr: Translate; now: number;
  open: Props["open"]; stop: () => void;
}) {
  const { state, feed } = task;
  const { busy } = useStreamAction(state);
  const first = state.recorded_first_ns ?? archive?.start_ns;
  const last = state.recorded_last_ns ?? archive?.end_ns;
  // An observer may have received data before this capture or after it stopped.
  const receipt = last ?? (state.recorded_events ? state.last_received_at_ns : null);
  const age = receipt ? now - Number(BigInt(receipt) / 1_000_000n) : undefined;
  const phase = state.phase === "RECEIVING" && (!receipt || age == null || age < 0 || age >= 5000)
    ? !receipt && state.recorded_events === 0 ? "STARTING" : "STALE" : state.phase;
  const interrupted = !state.recording || ["GAP", "STALE", "ERROR", "RECONNECTING"].includes(phase);
  const status = !state.recording ? tr("录制中断", "Recording interrupted")
    : interrupted ? tr("中断", "Interrupted") + " · " + feedLabel(phase, tr) : feedLabel(phase, tr);
  const title = description(task, tr);
  return <article id={taskId(state)} tabIndex={-1} className="recording-row" aria-label={title}>
    <div className="recording-name">
      <strong>{title}</strong>
      <span>{fields(state, tr)}</span>
    </div>
    <div className="recording-health">
      <span className={interrupted ? "recording-warning" : undefined}>{status}</span>
      <span title={localTime(receipt, language)}>{ageLabel(age, tr)}</span>
    </div>
    <div className="recording-actions">
      <button type="button" className="recording-link" onClick={() => open({
        source_id: feed.id, instrument: state.instrument, channels: state.channels, depth: state.depth,
      })}>{tr("定位", "Locate")}</button>
      {state.recording && <button type="button" className="recording-stop" data-action="STOP_RECORD"
        disabled={busy || !state.capture_id} onClick={stop}>{feedLabel("STOP_RECORD", tr)}</button>}
    </div>
    <details className="recording-details">
      <summary>{state.recorded_events?.toLocaleString() ?? "—"} {tr("条已录事件", "recorded events")}
        {state.gaps > 0 && <span className="recording-warning"> · {tr("上游缺口", "Feed gaps")} {state.gaps}</span>}</summary>
      <dl>
        <dt>{tr("标的标识", "Instrument ID")}</dt><dd>{state.instrument}</dd>
        <dt>{tr("录制编号", "Recording ID")}</dt><dd>{state.capture_id ?? "—"}</dd>
        <dt>{tr("首条录制", "First recorded")}</dt><dd>{localTime(first, language)}</dd>
        <dt>{tr("末条录制", "Last recorded")}</dt><dd>{localTime(last, language)}</dd>
        <dt>{tr("上游最后接收", "Last feed receipt")}</dt><dd>{localTime(state.last_received_at_ns, language)}</dd>
        <Latest state={state} tr={tr} />
        <dt>{tr("上游事件 / 缺口 / 重连", "Feed events / gaps / retries")}</dt>
        <dd>{state.events} / {state.gaps} / {state.reconnects}</dd>
        <dt>{tr("占用 / 上限", "Used / limit")}</dt>
        <dd>{state.recorded_bytes?.toLocaleString() ?? "—"} / {state.limit_bytes?.toLocaleString() ?? "—"} B</dd>
      </dl>
      {state.attached.includes("desktop") && <ObserverStop state={state} tr={tr} />}
    </details>
    {state.error && <div className="recording-warning">{issue(state.error, tr)}</div>}
    {state.recording && !state.capture_id && <div className="recording-warning">
      {tr("缺少录制编号，请刷新核实。", "Recording ID missing. Refresh to verify.")}</div>}
  </article>;
}

function StopRecording({ target, data, tr, close }: {
  target: Task; data?: Overview; tr: Translate; close: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const { state } = target;
  const { run, busy, change } = useStreamAction(state);
  const matches = data?.sources.find(f => f.id === state.source_id)?.subscriptions?.some(s =>
    s.recording && s.capture_id === state.capture_id && sameStream(s, state));
  const title = description(target, tr);
  useEffect(() => {
    const node = dialog.current;
    node?.showModal();
    return () => node?.close();
  }, []);
  if (change.isIdle) return <dialog className="recording-dialog" ref={dialog} aria-labelledby="recording-confirm"
    onCancel={close}>
    <h2 id="recording-confirm">{tr("停止此录制？", "Stop this recording?")}</h2>
    <p>{title}<br/>{fields(state, tr)}</p>
    <p className="recording-note">{state.instrument} · {state.capture_id}</p>
    <p>{matches ? tr("其他录制和独立观察将继续。", "Other recordings and independent observers will continue.")
      : issue("CAPTURE_CHANGED", tr)}</p>
    <div className="recording-actions">
      <button type="button" onClick={close}>{tr("取消", "Cancel")}</button>
      <button type="button" data-action="CONFIRM_STOP_RECORD" className="recording-stop" disabled={!matches || busy}
        onClick={() => {
          if (!matches || !state.capture_id) return;
          dialog.current?.close();
          run("STOP_RECORD", state.capture_id);
        }}>{feedLabel("STOP_RECORD", tr)}</button>
    </div>
  </dialog>;
  const saved = data?.datasets?.find(d => d.kind === "capture" && d.capture_id === state.capture_id
    && d.recording === false && d.source_id === state.source_id && sameStream(state, {
      source_id: d.source_id, instrument: d.instrument, channels: d.channels, depth: d.depth ?? 0,
    }));
  const verified = !matches && saved?.integrity === "VERIFIED" && saved.events >= state.recorded_events;
  const label = change.isPending ? tr("正在保存…", "Saving…")
    : change.isError ? issue((change.error as { code?: string })?.code, tr)
    : !verified ? tr("尚未确认保存，请刷新并核实归档。", "Save unconfirmed. Refresh and check the archive.")
    : saved.events === 0 ? tr("已停止，未录到事件。", "Stopped without any events.")
    : tr("已保存", "Saved") + " · " + saved.events.toLocaleString() + tr(" 条事件", " events");
  return <div className="recording-receipt" role="status">
    <span>{title} · {label}</span>
    {!change.isPending && <button type="button" className="recording-link" onClick={close}>{tr("关闭", "Dismiss")}</button>}
  </div>;
}

export function ActiveRecordings({ data, language, open }: Props) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const [target, setTarget] = useState<Task & { ticket: number }>();
  const ticket = useRef(0);
  const [now, setNow] = useState(Date.now);
  const { intervalMs } = useRefreshSettings();
  const tasks = data?.sources.flatMap(feed => (feed.subscriptions ?? [])
    .filter(s => s.recording || s.capture_id && ["CAPTURE_LIMIT", "CAPTURE_WRITE_FAILED", "PUBLIC_HOST_LOST"].includes(s.error ?? ""))
    .map(state => ({ feed, state }))) ?? [];
  const observers = data?.sources.flatMap(feed => (feed.subscriptions ?? [])
    .filter(s => !s.recording && s.attached.includes("desktop") && !tasks.some(task => task.state === s))
    .map(state => ({ feed, state }))) ?? [];
  const count = recordingCount(data);
  const running = tasks.length > 0;
  useEffect(() => {
    if (!running) return;
    // This clock can only age a receipt. The overview owns all polling.
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [running]);
  if (!running && !observers.length && !target && !data?.discovery_errors.includes("PUBLIC_FEED_UNAVAILABLE")) {
    return null;
  }
  const archives = new Map(data?.datasets?.filter(row => row.kind === "capture").map(row => [row.capture_id, row]));
  return <section id="active-recordings" className="recording-list" tabIndex={-1} aria-labelledby="recording-heading">
    <div className="recording-heading">
      <h2 id="recording-heading">{tr("正在录制", "Active recordings")}</h2>
      <span>{data ? count : "—"}</span>
      {running && !intervalMs && <span>{tr("自动刷新已关闭，点击刷新查看最新状态。", "Auto-refresh is off. Refresh to update status.")}</span>}
    </div>
    {data?.discovery_errors.includes("PUBLIC_FEED_UNAVAILABLE") && <p className="recording-warning">
      {tr("录制列表可能不完整，请刷新。", "Recording list may be incomplete. Refresh to check again.")}</p>}
    {target && <StopRecording key={target.ticket} target={target} data={data} tr={tr} close={() => setTarget(undefined)} />}
    {running && <div className="recording-tracks">
      {tasks.map(task => <RecordingRow key={taskId(task.state)} task={task} language={language} tr={tr}
        archive={archives.get(task.state.capture_id ?? undefined)} now={Math.max(now, Date.now())}
        open={open} stop={() => setTarget({ ...task, ticket: ++ticket.current })} />)}
    </div>}
    {observers.length > 0 && <details className="recording-note">
      <summary>{tr("独立桌面观察", "Independent desktop observations")} · {observers.length}</summary>
      {observers.map(task => <div className="recording-receipt" key={taskId(task.state)}>
        <span>{description(task, tr)} · {fields(task.state, tr)} · {feedLabel(task.state.phase, tr)}</span>
        <ObserverStop state={task.state} tr={tr} />
      </div>)}
    </details>}
  </section>;
}
