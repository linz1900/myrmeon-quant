import { useId, useState } from "react";
import { sameStream, supportsDepth, type Feed, type Scope, type Stream, type Subscription } from "../../marketOverview";
import type { Language } from "../../i18n";
import { feedLabel, instrumentFormat, issue, streamKey, type Translate, useStreamAction, verifiedBinding } from "./RecordingShared";
import { locateRecording } from "./RecordingList";
import "./recording.css";

export { ActiveRecordings, recordingCount } from "./RecordingList";
export { feedLabel, instrumentFormat } from "./RecordingShared";

function PredictionPicker({ feed, symbol, choose, tr }: {
  feed: Feed; symbol: string; choose: (value: string) => void; tr: Translate;
}) {
  const binding = verifiedBinding(feed, symbol.trim());
  const questions = [...new Set((feed.instruments ?? []).flatMap(row =>
    row.question && row.outcome ? [row.question] : []))];
  const [byId, setById] = useState(!questions.length || !!symbol && !(binding?.question && binding.outcome));
  const [question, setQuestion] = useState(binding?.question ?? "");
  const outcomes = (feed.instruments ?? []).filter(row => row.question === question && row.outcome);
  const id = useId();
  const manual = byId || !questions.length;
  return <>
    <div className="recording-label">
      <label htmlFor={id}>{manual ? tr("已验证的标识", "Verified instrument ID") : tr("预测合约", "Prediction market")}</label>
      {questions.length > 0 && <button type="button" className="recording-link" onClick={() => {
        setById(!manual);
        setQuestion("");
        choose("");
      }}>{manual ? tr("按问题选择", "Choose by question") : tr("按标识选择", "Use an ID")}</button>}
    </div>
    {manual ? <>
      <input id={id} value={symbol} placeholder="pm.…" maxLength={128} list={id + "-verified"} autoComplete="off"
        spellCheck={false} onChange={e => choose(e.currentTarget.value)} />
      <datalist id={id + "-verified"}>{feed.instruments?.map(row =>
        <option key={row.instrument} value={row.instrument}>{[row.question, row.outcome].filter(Boolean).join(" · ")}</option>)}</datalist>
      {binding && <p className="recording-note">{[binding.question, binding.outcome].filter(Boolean).join(" · ")}</p>}
    </> : <>
      <select id={id} value={question} onChange={e => { setQuestion(e.currentTarget.value); choose(""); }}>
        <option value="">{tr("请选择预测合约", "Choose a question")}</option>
        {questions.map(item => <option key={item} value={item}>{item}</option>)}
      </select>
      {question && <p className="recording-note">{question}</p>}
      <div className="recording-pick">
        <span>{tr("结果代币", "Outcome")}</span>
        <div role="group" aria-label={tr("结果代币", "Outcome")}>
          {outcomes.map(row => {
            const ambiguous = outcomes.filter(other => row.outcome === other.outcome).length !== 1;
            return <button type="button" key={row.instrument} aria-pressed={symbol === row.instrument} disabled={ambiguous}
              onClick={() => choose(row.instrument)}>{row.outcome}</button>;
          })}
        </div>
      </div>
      {outcomes.length !== new Set(outcomes.map(row => row.outcome)).size && <p className="recording-note">
        {tr("同名结果请按已验证标识选择。", "Use a verified ID for outcomes sharing a label.")}</p>}
      {binding && <details className="recording-note"><summary>{tr("已验证的标识", "Verified instrument ID")}</summary>{binding.instrument}</details>}
    </>}
  </>;
}

function RecordingActions({ stream, state, valid, tr, onLocate }: {
  stream: Stream; state?: Subscription; valid: boolean; tr: Translate; onLocate?: () => void;
}) {
  const { busy, run, change } = useStreamAction(stream);
  return <>
    <div className="recording-note" role="status">
      {busy ? tr("正在处理…", "Working…") : change.isError
        ? <span className="recording-warning">{issue((change.error as { code?: unknown })?.code, tr)}</span>
        : state?.recording ? tr("此设置正在录制。", "Already recording these settings.")
        : change.data === "CHECKED" ? <span className="recording-ok">{tr("连接测试通过，未启动录制。", "Connection checked. No recording started.")}</span>
        : change.variables?.action === "RECORD" && change.isSuccess
          ? tr("请刷新列表确认录制状态。", "Refresh to confirm recording status.")
          : tr("切换市场不影响正在录制的任务。", "Switching markets keeps recordings running.")}
    </div>
    <div className="recording-actions">
      <button type="button" data-action="CHECK" disabled={!valid || busy} onClick={() => run("CHECK")}>{feedLabel("CHECK", tr)}</button>
      {state?.recording
        ? <button type="button" className="primary" disabled={busy} onClick={() => { onLocate?.(); locateRecording(state); }}>
          {tr("定位录制", "Locate recording")}</button>
        : <button type="button" className="primary" data-action="RECORD" disabled={!valid || busy} onClick={() => run("RECORD")}>
          <svg aria-hidden="true" width="16" height="16" viewBox="0 0 20 20">
            <circle cx="10" cy="10" r="8" stroke="currentColor" strokeWidth="1.6" fill="none"/>
            <circle cx="10" cy="10" r="4" fill="currentColor"/>
          </svg>{feedLabel("RECORD", tr)}</button>}
    </div>
  </>;
}

export function FeedControls({ language, feed, initial, fieldLabel, reuse, known = [], onLocate, onCaptures }: {
  language: Language; feed: Feed; initial: string; fieldLabel: (code: string) => string; onCaptures: () => void;
  reuse?: Scope; known?: string[]; onLocate?: () => void;
}) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const selected = reuse?.source_id === feed.id && reuse.instrument === initial ? reuse : undefined;
  const [symbol, setSymbol] = useState(initial);
  const [fields, setFields] = useState(selected?.channels ?? feed.fields.slice(0, 1));
  const levels = (feed.depths ?? []).filter(d => supportsDepth(feed, d));
  const [depthText, setDepthText] = useState(() =>
    String((selected?.channels?.includes("DEPTH") ? selected.depth : levels[0]) ?? ""));
  const list = useId();
  if (feed.kind === "local") return null;
  if (!feed.subscribable) return <p className="recording-note">{tr("此行情源暂不支持录制。", "Recording unavailable for this source.")}</p>;
  const prediction = feed.product === "PREDICTION";
  const instrument = prediction ? symbol.trim() : symbol.trim().replace(/[a-z]/g, ch => ch.toUpperCase());
  const channels = feed.fields.filter(f => fields.includes(f));
  const changed = fields.length !== channels.length;
  const depth = /^[0-9]+$/.test(depthText) ? Number(depthText) : 0;
  const max = feed.max_depth;
  const validDepth = supportsDepth(feed, depth);
  const limit = max != null && tr("上限 " + max + " 档", "Max " + max + " levels");
  const book = channels.includes("DEPTH");
  const stream = { source_id: feed.id, instrument, channels, depth: book ? depth : 1 };
  const state = feed.subscriptions?.find(s => s.recording && sameStream(stream, s));
  const format = instrumentFormat(feed.id);
  const symbols = known.filter(s => format.pattern.test(s));
  const problem = prediction && !feed.instruments?.length
    ? tr("此行情源暂无已验证的公开合约。", "No verified public instruments for this source.")
    : prediction && (!format.pattern.test(instrument) || !verifiedBinding(feed, instrument))
      ? tr("请选择明确的结果或已验证的标识。", "Select an outcome or a verified ID.")
    : !format.pattern.test(instrument) ? tr("请输入交易所代码，例如 ", "Enter a venue symbol such as ") + format.hint
    : changed ? tr("原字段已变更，请重新选择录制字段。", "Available fields changed. Choose channels again.")
    : !channels.length ? tr("请至少选择一个字段。", "Choose at least one channel.")
    : book && !validDepth ? max == null ? tr("请选择可用的盘口深度。", "Choose an available depth.")
      : tr("请输入 1 至 " + max + " 之间的整数。", "Enter a whole number from 1 to " + max + ".")
    : "";
  return <div className="recording-form">
    {prediction ? <PredictionPicker feed={feed} symbol={symbol} tr={tr} choose={setSymbol} /> : <>
      <div className="recording-label">
        <label htmlFor={list}>{tr("录制标的", "Instrument")}</label>
        {symbols.length > 0 && <span>{tr("已知标的", "Known symbols")} {symbols.length}</span>}
      </div>
      <input id={list} list={list + "-known"} maxLength={128} value={symbol} placeholder={format.hint} spellCheck={false} autoComplete="off"
        onChange={e => setSymbol(e.currentTarget.value)} />
      <datalist id={list + "-known"}>{symbols.map(s => <option key={s} value={s} />)}</datalist>
    </>}
    <fieldset className="recording-fields">
      <legend>{tr("录制字段", "Recording fields")}<span>{tr("可多选", "Select one or more")}</span></legend>
      <div>{feed.fields.map(f => <label key={f}>
        <input type="checkbox" aria-label={fieldLabel(f)} checked={channels.includes(f)} disabled={f === "DEPTH" && !levels.length && max == null && !book}
          onChange={e => setFields(e.currentTarget.checked ? [...channels, f] : channels.filter(v => v !== f))} />
        <span>{fieldLabel(f)}{f === "DEPTH" && !book && limit && <small> · {limit}</small>}</span>
      </label>)}</div>
    </fieldset>
    {book && <div className="recording-pick">
      <span>{tr("盘口深度", "Book depth")}</span>
      <div role="group" aria-label={tr("盘口深度", "Book depth")}>
        {levels.map(d => <button type="button" aria-pressed={d === depth} key={d} onClick={() => setDepthText(String(d))}>
          {d}{tr(" 档", "")}</button>)}
      </div>
    </div>}
    {book && max != null && <div className="recording-depth">
      <label htmlFor={list + "-depth"}>{tr("自填档位", "Custom depth")}</label>
      <input type="number" id={list + "-depth"} inputMode="numeric" min={1} max={max} step={1}
        value={depthText} onChange={e => setDepthText(e.currentTarget.value)}
        aria-describedby={list + "-limit"} aria-invalid={!validDepth} />
      <span id={list + "-limit"}>{limit}</span>
    </div>}
    <div className="recording-foot">
      {problem && <p className="recording-note">{problem}</p>}
      {selected?.channels && <button type="button" className="recording-link" onClick={onCaptures}>
        {tr("查看数据资料库", "View data library")}</button>}
      <RecordingActions key={JSON.stringify(streamKey(stream))} stream={stream} state={state} valid={!problem}
        tr={tr} onLocate={onLocate} />
    </div>
  </div>;
}
