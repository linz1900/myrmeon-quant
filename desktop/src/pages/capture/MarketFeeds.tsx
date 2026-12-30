import { useRef, useState } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { controlStream, marketOverview, sameStream, type Action, type Dataset, type Feed,
  type Scope, type Stream, type Subscription } from "../../marketOverview";
import { t, type Language } from "../../i18n";
import { useAutoQuery, useRefreshSettings } from "../../refresh";
import { timestamp } from "../research/LocalMarkets";

type Translate = (zh: string, en: string) => string;
type Props = { language: Language; open: (scope: Scope) => void };
const actions: Record<Action, [string, string]> = {
  CHECK: ["测试连接", "Test connection"], SUBSCRIBE: ["录制时自动连接", "Connects when recording"],
  PAUSE: ["暂停观察", "Pause observation"], RESUME: ["恢复观察", "Resume observation"],
  STOP: ["停止观察", "Stop observation"], RECORD: ["开始录制", "Start recording"],
  STOP_RECORD: ["停止录制", "Stop recording"],
};
const states: Record<string, [string, string]> = {
  STARTING: ["正在连接", "Connecting"], RECEIVING: ["正在接收", "Receiving"],
  STALE: ["数据已过期", "Stale data"], GAP: ["存在缺口", "Data gap"],
  RECONNECTING: ["正在重连", "Reconnecting"], PAUSED: ["已暂停", "Paused"],
  ERROR: ["连接异常", "Feed error"], STOPPED: ["已停止", "Stopped"],
  CHECKED: ["连接测试通过", "Connection test passed"], NOT_SUBSCRIBED: ["未接收", "Not receiving"],
  SELECT_INSTRUMENT: ["选择标的", "Select an instrument"], SELECT_PERIOD: ["需核验数据区间", "Data range required"],
  COVERAGE_MISSING: ["区间覆盖不足", "Incomplete coverage"], ENGINE_INPUT_REQUIRED: ["缺少引擎可读数据", "Engine input missing"],
  RULES_REQUIRED: ["缺少市场规则", "Missing market rules"], PUBLIC_FEED_UNAVAILABLE: ["暂无公开接口", "Public feed unavailable"],
  PRIVATE_ACCOUNTS_HIDDEN: ["账户信息不可见", "Account details hidden"], ENGINE_UNAVAILABLE: ["引擎不支持", "Engine unavailable"],
  CHECK_FEED: ["检查行情连接", "Check the feed"], IMPORT_DATA: ["导入所需行情", "Import market data"],
  MAP_INPUT: ["核对字段和引擎支持", "Check field mapping and engine support"],
  CONFIGURE_RULES: ["配置市场规则", "Configure market rules"], CHECK_ACCESS: ["检查授权", "Check access"],
  CHECK_ACCOUNT: ["查看账户限制", "Check account restrictions"], ...actions,
};
export function feedLabel(code: string, tr: Translate) {
  return Object.hasOwn(states, code) ? tr(...states[code]) : Object.hasOwn(issues, code) ? tr(...issues[code]) : code;
}

const issues: Record<string, [string, string]> = {
  INSTRUMENT_INVALID: ["标的格式有误。", "Invalid instrument format."],
  PUBLIC_SOURCE_UNAVAILABLE: ["请检查本机公开行情源配置。", "Check local public feed settings."],
  GAMMA_BINDING_REQUIRED: ["此标的缺少已验证的 Gamma 绑定。", "This instrument needs a verified Gamma binding."],
  PUBLIC_SOURCE_CHANGED: ["行情源已变化，请先停止原有的行情接收和录制。", "The source changed. Stop the old observation and recording first."],
  PUBLIC_FEED_BUSY: ["行情源忙，请刷新后重试。", "The feed is busy. Refresh before retrying."],
  PUBLIC_FEED_NOT_RECEIVING: ["暂未收到有效行情，请检查连接。", "No valid data yet. Check the connection."],
  PUBLIC_CHECK_TIMEOUT: ["连接测试超时，请检查网络。", "Connection test timed out. Check the network."],
  PUBLIC_CHECK_FAILED: ["连接测试失败，请核对标的和网络。", "Connection test failed. Check the instrument and network."],
  PUBLIC_STREAM_INTERRUPTED: ["行情中断，请检查连接。", "Feed interrupted. Check the connection."],
  PUBLIC_HOST_LOST: ["本地接收器失联，请停止后重新录制。", "Reader offline. Stop and restart recording."],
  CAPTURE_LIMIT: ["已达到录制上限，请检查存储空间。", "Recording limit reached. Check available storage."],
};
function issue(code: unknown, tr: Translate) {
  return typeof code === "string" && Object.hasOwn(issues, code) ? tr(...issues[code])
    : tr("未能确认操作结果。请刷新状态并检查标的和连接。", "Outcome unconfirmed. Refresh and check the instrument and connection.");
}

export function instrumentFormat(id: string) {
  if (id === "adapter:polymarket") return { hint: "pm.…", pattern: /^pm\.[a-f0-9]{64}$/ };
  if (id === "reference:okx-swap") return { hint: "BTC-USDT-SWAP", pattern: /^(?=.{1,48}$)[A-Z0-9]+-[A-Z0-9]+-SWAP$/ };
  if (id === "reference:okx-spot") return { hint: "BTC-USDT", pattern: /^(?=.{1,48}$)[A-Z0-9]+-[A-Z0-9]+$/ };
  if (id.startsWith("local:")) return { hint: "", pattern: /^[a-zA-Z0-9._:/-]{1,128}$/ };
  return { hint: "BTCUSDT", pattern: /^[A-Z0-9]{2,40}$/ };
}

function Latest({ state, tr }: { state: Subscription; tr: Translate }) {
  const payload = state.latest?.payload;
  if (!payload) return null;
  function number(value: unknown) {
    return (typeof value === "number" || typeof value === "string") && /^-?[0-9.]+(?:[eE][+-]?[0-9]+)?$/.test(String(value))
      ? String(value) : "—";
  }
  function best(levels: unknown) {
    if (!Array.isArray(levels)) return "—";
    return number(Array.isArray(levels[0]) ? levels[0][0] : levels[0]?.price);
  }
  return payload.price != null ? <>
    <dt>{tr("最近成交价 / 数量", "Last price / size")}</dt>
    <dd>{number(payload.price)} / {number(payload.qty)}</dd>
  </> : <>
    <dt>{tr("最近买一 / 卖一", "Last bid / ask")}</dt>
    <dd>{payload.bids ? best(payload.bids) : number(payload.bid)} / {payload.asks ? best(payload.asks) : number(payload.ask)}</dd>
  </>;
}

function Controls({ stream, state, language, valid }: {
  stream: Stream; state?: Subscription; language: Language; valid: boolean;
}) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const client = useQueryClient();
  const { intervalMs } = useRefreshSettings();
  const submitted = useRef(false);
  const key = ["market-subscription", stream.source_id, stream.instrument, stream.depth, [...stream.channels].sort()];
  const busy = useIsMutating({ mutationKey: key }) > 0;
  const change = useMutation({
    mutationKey: key, retry: false, networkMode: "always",
    mutationFn: (action: Action) => controlStream(action, stream),
    onSettled: async () => {
      await client.invalidateQueries({ queryKey: ["market-overview"] });
      submitted.current = false;
    },
  });
  const attached = state?.attached.includes("desktop");
  function button(action: Action) {
    return <button type="button" className={action === "RECORD" ? "primary" : "ghost"}
      data-action={action} disabled={busy || !valid} onClick={() => {
        if (submitted.current || busy || !valid) return;
        submitted.current = true;
        change.mutate(action);
      }}>{tr(...actions[action])}</button>;
  }
  return <div className="md-stream">
    <div className="md-buttons">
      {state?.recording && <strong>{tr("录制中", "Recording")}</strong>}
      {attached && button("STOP")}
      {button(state?.recording ? "STOP_RECORD" : "RECORD")}
    </div>
    <div role="status">
      {busy ? t(language, "loading") : change.isError
        ? <span className="md-alert">{issue((change.error as { code?: unknown })?.code, tr)}</span>
        : null}
    </div>
    {state && <>
      <dl>
        <dt>{tr("上游状态", "Upstream")}</dt><dd>{feedLabel(state.phase, tr)}</dd>
        <dt>{tr("最近有效事件", "Last valid event")}</dt>
        <dd>{state.last_received_at_ns ? timestamp(String(state.last_received_at_ns), language) : "—"}</dd>
        <Latest state={state} tr={tr} />
        <dt>{tr("事件 / 缺口 / 重连", "Events / gaps / retries")}</dt>
        <dd>{state.events} / {state.gaps} / {state.reconnects}</dd>
        <dt>{tr("已录事件", "Recorded events")}</dt><dd>{state.recorded_events}</dd>
        <dt>{tr("占用 / 上限", "Used / limit")}</dt><dd>{state.recorded_bytes?.toLocaleString()} / {state.limit_bytes?.toLocaleString()} B</dd>
      </dl>
      {state.error && <p className="md-alert">{issue(state.error, tr)}</p>}
      {!intervalMs && <p className="md-note">{tr("自动刷新已关闭。点击刷新查看最新状态。", "Auto-refresh is off. Refresh for the latest status.")}</p>}
    </>}
  </div>;
}

const identity = (s: Stream) => JSON.stringify([s.source_id, s.instrument, s.channels, s.depth]);
export function FeedControls({ language, feed, initial, fieldLabel, onCaptures }: {
  language: Language; feed: Feed; initial: string; fieldLabel: (code: string) => string; onCaptures: () => void;
}) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const active = feed.subscriptions?.find(s => (!initial || s.instrument === initial) && (s.attached.includes("desktop") || s.recording));
  const [symbol, setSymbol] = useState(initial || active?.instrument || "");
  const [fields, setFields] = useState(active?.channels ?? feed.fields.slice(0, 1));
  const [depth, setDepth] = useState(active?.depth ?? feed.depths?.[0] ?? 1);
  if (feed.kind === "local") return null;
  if (!feed.subscribable) return <p className="md-note">{tr("此行情源暂不支持录制。",
    "Recording unavailable for this source.")}</p>;
  const prediction = feed.product === "PREDICTION";
  const instrument = prediction ? symbol.trim() : symbol.trim().toUpperCase();
  const channels = feed.fields.filter(f => fields.includes(f));
  const stream = { source_id: feed.id, instrument, channels, depth: channels.includes("DEPTH") ? depth : 1 };
  const subscriptions = feed.subscriptions ?? [];
  const state = subscriptions.find(s => sameStream(stream, s));
  const format = instrumentFormat(feed.id);
  const valid = format.pattern.test(instrument) && !!channels.length;
  return <>
    <div className="md-section"><strong>{tr("行情录制", "Record market data")}</strong>
      <button className="link" onClick={onCaptures}>{t(language, "libraryTab")} →</button></div>
    <label className="md-input">{tr("标的", "Instrument")}
      <input maxLength={prediction ? 67 : 48} value={symbol} placeholder={format.hint}
        onChange={e => setSymbol(e.currentTarget.value)} /></label>
    <fieldset className="md-buttons"><legend>{tr("录制内容", "Channels")}</legend>
      {feed.fields.map(f => <label key={f}><input type="checkbox" checked={channels.includes(f)}
        onChange={e => setFields(e.currentTarget.checked ? [...fields, f] : fields.filter(v => v !== f))} />{fieldLabel(f)}</label>)}
      {channels.includes("DEPTH") && <label>{tr("档位", "Levels")} <select value={depth} onChange={e => setDepth(Number(e.currentTarget.value))}>
        {feed.depths?.map(d => <option key={d}>{d}</option>)}</select></label>}
    </fieldset>
    {!valid && <p className="md-note">{prediction
      ? tr("填写已验证的 pm. 标识（64 位小写十六进制）并选择字段。", "Enter the verified pm. ID (64 lowercase hex digits) and choose fields.")
      : tr("填写交易对代码并选择至少一个字段。", "Enter a symbol and choose at least one channel.")}</p>}
    <Controls key={identity(stream)} stream={stream} state={state} language={language} valid={valid} />
    {subscriptions.filter(s => s !== state && (s.attached.includes("desktop") || s.recording)).map(s =>
      <button key={identity(s)} className="md-related" onClick={() => { setSymbol(s.instrument); setFields(s.channels); setDepth(s.depth); }}>
        <span>{s.instrument} · {s.channels.map(fieldLabel).join(" / ")} · {s.depth}</span>{feedLabel(s.phase, tr)} →</button>)}
  </>;
}

export function Coverage({ data, language, open }: Props & { data: Pick<Dataset,
  "source_id" | "instrument" | "start_ns" | "end_ns" | "integrity" | "usable"> }) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const { source_id, instrument, start_ns, end_ns, integrity, usable } = data;
  const range = start_ns && end_ns && BigInt(start_ns) >= 0 && BigInt(start_ns) < BigInt(end_ns) && BigInt(end_ns) < 2n ** 63n
    ? { start_ns, end_ns } : {};
  return <div className="md-coverage">
    <span>{tr("覆盖范围", "Coverage")} · {start_ns ? timestamp(start_ns, language) : "—"} – {end_ns ? timestamp(end_ns, language) : "—"}</span>
    <span>{tr("完整性", "Integrity")} · {integrity === "VERIFIED" ? tr("已核验", "Verified")
      : integrity === "INVALID" ? tr("校验失败", "Invalid") : tr("未核验", "Unverified")}</span>
    <span>{usable && integrity === "VERIFIED" ? tr("区间可用于回测", "Usable for backtesting")
      : tr("尚无可确认的回测区间", "No verified backtest interval")}</span>
    {source_id && instrumentFormat(source_id).pattern.test(instrument) ? <button className="link" onClick={() => open({ source_id, instrument, ...range })}>
      {t(language, "overviewTab")} · {instrument} →</button>
      : <span>{tr("来源未绑定，无法定位标的", "No source binding for this instrument")}</span>}
  </div>;
}

export function PublicCaptures({ language, open, onSources, empty, query }: Props & { query: string; onSources: () => void; empty: boolean }) {
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const auto = useAutoQuery(true);
  const { data, isError } = useQuery({
    queryKey: ["market-overview"], queryFn: () => marketOverview(), retry: false, ...auto,
  });
  if (isError) return <p className="md-alert">{tr("公开录制状态读取失败，请刷新。", "Could not read recordings. Refresh to try again.")}</p>;
  if (!data) return null;
  const streams = data.sources.flatMap(f => (f.subscriptions ?? []).filter(s => s.attached.includes("desktop") || s.recording))
    .filter(s => [s.instrument, s.source_id].join(" ").toLowerCase().includes(query));
  const history = data.datasets?.filter(d => d.kind === "capture" &&
    [d.instrument, d.source_id, d.capture_id].join(" ").toLowerCase().includes(query)) ?? [];
  return <section className="md-recordings">
    <div className="md-section"><strong>{tr("公开行情录制", "Public recordings")}</strong>
      <button className="link" onClick={onSources}>{t(language, "sourcesTab")} →</button></div>
    {data.discovery_errors.includes("PUBLIC_FEED_UNAVAILABLE") && <p className="md-alert">
      {tr("部分录制记录无法读取，请刷新。", "Recording list may be incomplete. Refresh to check again.")}</p>}
    {streams.map(s => <article key={identity(s)}>
      <strong>{s.instrument} · {s.source_id} · {s.channels.join(" / ")} · {s.depth}</strong>
      <Controls stream={s} state={s} language={language} valid />
    </article>)}
    {history.map(d => <article key={d.capture_id}>
      <strong>{d.instrument} · {d.source_id} · {d.channels.join(" / ")}</strong>
      <p>{d.capture_id} · {d.events} {tr("条事件", "events")} · {t(language, "captureGaps")} {d.gaps ?? "—"}
        {" · "}{d.recorded_bytes ?? "—"} / {d.limit_bytes ?? "—"} B</p>
      <Coverage data={d} language={language} open={open} />
    </article>)}
    {empty && !history.length && !streams.length && <p className="md-note">{query ? tr("无匹配的录制", "No matching recordings") : t(language, "captureStart")}</p>}
  </section>;
}
