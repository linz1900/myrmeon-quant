import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { localOperations } from "../../api";
import { t, type Language } from "../../i18n";
import { currentPrices, readerObservation, type Feed, type Reader, type MarketEntry, type Overview, type Scope } from "../../marketOverview";
import { serviceStatusLabel } from "../../personalAccounts";
import { Icon, LocalMarkets, timestamp } from "../research/LocalMarkets";
import { FeedControls, feedLabel } from "./MarketFeeds";
import "./directory.css";

type Props = {
  language: Language;
  data?: Overview;
  active?: boolean;
  scope?: Scope;
  setScope: (scope?: Scope) => void;
  onCaptures: () => void;
  local: string | null;
  onLocal: (id: string | null) => void;
};

type Translate = (zh: string, en: string) => string;
type Tone = "ready" | "limited" | "blocked" | "muted";

const labels: Record<string, [string, string]> = {
  BOOK_SNAPSHOT: ["盘口快照", "Book snapshot"], BOOK_DELTA: ["盘口变动", "Book update"],
  INDIVIDUAL_TRADE: ["逐笔成交", "Trades"], AGGREGATE_TRADE: ["聚合成交", "Aggregate trades"],
  PERP_MARK: ["标记价格", "Mark"], PERP_INDEX: ["指数", "Index"], PERP_FUNDING: ["资金费率", "Funding"],
  RECENT: ["近期收到", "Recently received"], UNKNOWN: ["未知", "Unknown"], PARTIAL: ["数据不完整", "Incomplete"],
  SPOT: ["现货", "Spot"], PERP: ["永续合约", "Perpetuals"], PREDICTION: ["预测市场", "Prediction"],
  SECURITY: ["证券", "Securities"], FX: ["外汇", "FX"],
  TRADE: ["成交", "Trades"], QUOTE: ["报价", "Quotes"], DEPTH: ["盘口", "Depth"],
  MARK: ["标记价格", "Mark"], INDEX: ["指数", "Index"], FUNDING: ["资金费率", "Funding"],
  LOCAL: ["本地数据", "Local data"], FILE: ["文件", "File"], WS: ["WebSocket", "WebSocket"],
  public: ["公开行情", "Public"], reference: ["策略参考", "Reference"], local: ["本地数据", "Local data"],
  adapter: ["交易所", "Exchange"], READY: ["可用", "Available"], FRESH: ["数据有效", "Fresh data"],
  READER_ATTACHED: ["已接入 · 时效待核实", "Linked · freshness unverified"],
  READER_OFFLINE: ["本机未接入", "Reader offline"],
  NO_RECENT_PRICE: ["暂无近期报价", "No recent quote"],
  UNVERIFIED: ["未核实", "Unverified"], REFERENCE_ONLY: ["仅参考", "Reference"],
  ACCOUNT_RESTRICTED: ["请查看关联账户", "Check linked account"], ACCOUNTS_UNAVAILABLE: ["账户未知", "Unknown"],
  NOT_SUPPORTED: ["不支持", "Unsupported"], MIXED: ["按账户", "Varies"], SCOPED: ["部分可用", "Limited"],
  NO_AUTHORIZATION: ["未授权", "No grant"], NOT_CONFIGURED: ["未配置", "Not set up"],
  LOCAL_ONLY: ["不支持", "Unsupported"], PAPER_PERMISSION_REQUIRED: ["未获授权", "No grant"],
  FEE_UNAVAILABLE: ["费率缺失", "Fees missing"], DELIVERY_UNAVAILABLE: ["交收日未知", "Missing date"],
  STALE: ["已过期", "Stale"], HALTED: ["停牌", "Halted"], REOPEN_REQUIRED: ["等待报价", "Awaiting quote"],
  CLOSED: ["休市", "Closed"], MISSING: ["暂无数据", "No data"],
  VENUE_RECONCILIATION_INCOMPLETE: ["交易所记录尚未核对完整", "Venue reconciliation incomplete"],
  ORDER_RESERVES_RETAINED: ["已保留旧单预占，新单逐笔核验", "Original holds retained. New orders require individual review."],
  PARENT_STOP: ["新单发送已停止", "New orders stopped"],
};

export function label(code: string, tr: Translate) {
  return Object.hasOwn(labels, code) ? tr(...labels[code]) : feedLabel(code, tr);
}

function Status({ tone, value }: { tone: Tone; value: string }) {
  return <span className="md-status" data-tone={tone}>{value}</span>;
}

type Operation = keyof MarketEntry["operations"];

function accountReason(a: MarketEntry["accounts"][number], tr: Translate) {
  if (a.send_control === "PARENT_STOP") return label("PARENT_STOP", tr);
  if (!a.configured) return tr("未配置账户凭据", "Credentials missing");
  if (a.service_status === "offline") return tr("本机服务未启动", "Service not running");
  if (a.service_status !== "available" && a.service_status !== "needs_review")
    return serviceStatusLabel(a.service_status, tr("zh","en") === "zh" ? "zh" : "en");
  if (a.trading_authorized === false) return tr("本机未授权", "No local grant");
  if (a.trading_authorized !== true) return tr("授权待核实", "Grant unverified");
  if (a.read_status !== "MATCHED") return tr("账户同步待核实", "Sync unverified");
  if (a.reader_offline) return tr("行情接收已断开", "Feed disconnected");
  if (a.send_control !== "AUTHORIZED") return tr("发送权限未确认", "Send access unconfirmed");
  if (a.reason === "NO_RECENT_PRICE") return label(a.reason, tr);
  if (a.scoped) return tr("权限范围受限", "Limited access");
  if (a.ready) return tr("新单逐笔核验", "Checked per order");
  return a.reason && Object.hasOwn(labels,a.reason) ? label(a.reason,tr) : tr("账户恢复待核实", "Recovery unverified");
}

function AvailabilityCell({ row, opKey, data, tr }: { row: MarketEntry; opKey: Operation; data: Overview; tr: Translate }) {
  const op = row.operations[opKey];
  if (op.supported !== true) return <span>{supportText(op.supported, tr)}</span>;
  const info = (value: string, tone: Tone = "muted") => <Status tone={tone} value={value} />;
  if (row.kind === "adapter") {
    if (opKey === "LIVE") {
      if (data.accounts_error) return info(tr("账户状态读取失败", "Account status unavailable"), "limited");
      if (!row.accounts.length) return info(tr("未配置交易账户", "No account configured"));
      const reasons = new Set(row.accounts.map(a => accountReason(a,tr)));
      const recent = row.accounts.filter(a => a.recent_price).length;
      const total = row.accounts.length;
      const coverage = recent ? tr("近期报价", "Recent quotes") + " · " + recent + "/" + total : label("NO_RECENT_PRICE", tr);
      if (row.symbol && recent < total && row.accounts.every(a => a.ready || a.reason === "NO_RECENT_PRICE"))
        return info(coverage, "limited");
      const status = reasons.size > 1 ? info(tr("按账户查看", "Varies by account"))
        : !row.accounts.every(a => a.ready) ? info(accountReason(row.accounts[0],tr), "limited")
        : row.symbol && op.ready !== true ? info(label("ACCOUNT_RESTRICTED", tr), "limited")
        : info(tr("新单逐笔核验", "Checked per order"), "ready");
      return <>{status}{row.symbol && <small className="md-supported">{coverage}</small>}</>;
    }
    if (op.reason === "ENGINE_UNAVAILABLE" || op.reason === "PAPER_PERMISSION_REQUIRED")
      return info(label(op.reason,tr),"limited");
    if (opKey === "BACKTEST" && !row.symbol) {
      const records = data.datasets?.filter(d => d.source_id && row.sources.includes(d.source_id)) ?? [];
      if (records.some(d => d.usable && d.integrity === "VERIFIED")) return info(tr("有可用回测数据","Replay data available"),"ready");
      if (records.length) return info(tr("已有数据，需核验区间","Check stored coverage"));
      return info(data.discovery_errors.length ? tr("数据范围待核实","Coverage unverified") : tr("需要历史数据","Historical data required"));
    }
    if (opKey === "PAPER" && !row.symbol) return info(tr("按策略配置", "Set up per strategy"));
    if (opKey === "OBSERVE" && !row.symbol) {
      const feed = data.sources.find(f => row.sources.includes(f.id));
      if (feed?.subscriptions?.some(s => s.recording && s.phase === "RECEIVING")) return info(tr("录制中","Recording"),"ready");
      if (feed?.subscribable && ["NOT_SUBSCRIBED","STOPPED"].includes(feed.status)) return info(tr("可录制","Recording supported"),"ready");
      if (feed) return <FeedState feed={feed} tr={tr} />;
    }
  }
  if (op.reason === "SELECT_INSTRUMENT") return info(tr("按标的核验","Checked per instrument"));
  if (op.reason === "SUBSCRIBE" || op.reason === "NOT_SUBSCRIBED") return info(tr("未接收行情","No feed active"));
  return info(label(op.reason,tr), op.ready ? "ready" : "muted");
}

export function product(item: Pick<Feed | MarketEntry, "venue" | "kind" | "product">, tr: Translate) {
  if (item.venue === "Binance" && item.product === "PERP" && item.kind !== "local") {
    return tr("USD-M 永续", "USD-M perpetuals");
  }
  return label(item.product, tr);
}

function FeedState({ feed, tr }: { feed: Feed; tr: Translate }) {
  const status = feed.status;
  if (status === "MIXED") return <Status tone="limited" value={tr("各标的状态不同", "Status varies by instrument")} />;
  return <Status tone={["FRESH", "RECEIVING"].includes(status) ? "ready" : status === "UNVERIFIED" ? "muted" : "limited"}
    value={status === "UNVERIFIED" && feed.kind !== "local" ? tr("连接未核实", "Not checked") : label(status, tr)} />;
}

function AccountDetails({ row, language, tr }: { row: MarketEntry; language: Language; tr: Translate }) {
  return <>
    <div className="md-section">
      <strong>{tr("关联账户", "Accounts")}</strong>
      <button className="link" onClick={() => { window.location.hash = "#/settings/accounts"; }}>
        {tr("管理交易账户", "Manage accounts")} <Icon name="arrow" />
      </button>
    </div>
    {!row.accounts.length && <p className="muted">{tr("暂无可显示的账户", "No account details available")}</p>}
    {row.accounts.map(account => <div className="md-account" key={account.name}>
      <strong>{account.name}</strong>
      <Status tone={account.ready ? account.scoped ? "limited" : "ready" : "muted"}
        value={accountReason(account,tr)} />
      <small>{account.configured ? tr("凭据已配置","Credentials configured") : tr("未配置凭据","Credentials missing")}
        {row.symbol && account.reason !== "NO_RECENT_PRICE" && " · " + (account.recent_price
          ? tr("近期收到报价", "Recent quote") : label("NO_RECENT_PRICE", tr))}</small>
      <small>{tr("服务", "Service")} · {account.service_status === "needs_review" ? tr("运行中","Running") : serviceStatusLabel(account.service_status, language)}</small>
      <small>{account.read_status === "MATCHED" ? tr("本机同步已核实", "Local sync verified") : tr("本机同步未核实", "Local sync unverified")}
        {" · "}{account.trading_authorized === true ? tr("本机已授权", "Local grant active") :
          account.trading_authorized === false ? tr("本机未授权", "No local grant") : tr("授权未核实", "Grant unverified")}</small>
    </div>)}
  </>;
}

function ReaderDetails({ rows, tr, language, now }: { rows: Reader[]; tr: Translate; language: Language; now: number }) {
  const groups = new Map<string, Reader[]>();
  for (const [index, row] of rows.entries()) {
    const key = row.account + "/" + (row.session ?? "legacy-" + index);
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key)!.push(row);
  }
  return <>
    <p className="md-note">{tr("按账户、标的和通道显示最近一次本机接收记录。5 秒后标为过期。接收器总量涵盖所有通道。",
      "Local receipts are shown per account, instrument and channel. They expire after 5 seconds. Reader totals cover all channels.")}</p>
    {Array.from(groups, ([key, observations]) => {
      const r = observations[0];
      return <div className="md-observation" key={key}>
        <div className="md-section"><strong>{r.account} · {tr("接收器", "Reader")} {r.session ?? "—"}</strong></div>
        <dl>
          <dt>{tr("接收器最近更新", "Last reader input")}</dt><dd>{r.reader_input_ns ? timestamp(r.reader_input_ns, language) : "—"}</dd>
          <dt>{tr("本机传递耗时", "Local delivery")}</dt><dd>{r.delivery_ms === null ? "—" : r.delivery_ms + " ms"}</dd>
          <dt>{tr("累计缺口 / 未补盘口", "Gaps / open book gaps")}</dt><dd>{r.gaps ?? "—"} / {r.open_gaps ?? "—"}</dd>
        </dl>
        {observations.map((row, i) => {
          const { age, state } = readerObservation(row, now);
          return <section className="md-binding" key={i}>
            <strong>{row.symbol} · {row.channel ? label(row.channel, tr) : row.alias}</strong>
            <Status tone={state === "RECENT" ? "ready" : state === "UNKNOWN" ? "muted" : "limited"} value={label(state, tr)} />
            <small>{row.alias} · {row.received_at_ns && age >= 0
              ? timestamp(row.received_at_ns, language) + " · " + Math.floor(age / 1000) + tr(" 秒前", " s ago")
              : tr("接收时间未知", "Receipt time unknown")}</small>
            {row.strategies.length > 0 && <small>{tr("订阅策略", "Subscribers")} · {row.strategies.join(", ")}</small>}
          </section>;
        })}
      </div>;
    })}
  </>;
}

function SourceDiagnostics({ feed, language, tr, now, row }: {
  feed: Feed; language: Language; tr: Translate; now: number; row: MarketEntry;
}) {
  return <>
    <h3>{feed.name}</h3>
    <dl>
      <dt>{tr("供应商", "Provider")}</dt><dd>{feed.provider}</dd>
      <dt>{t(language, "marketColumn")}</dt><dd>{feed.venue} · {product(feed, tr)}</dd>
      <dt>{tr("接入方式", "Transport")}</dt><dd>{feed.transport.map(v => label(v, tr)).join(" / ")}</dd>
      <dt>{tr("行情类型", "Fields")}</dt><dd>{feed.fields.map(v => label(v, tr)).join(" · ")}</dd>
      <dt>{feed.kind === "local" ? tr("状态", "Status") : tr("公开订阅状态", "Public subscription")}</dt><dd><FeedState feed={feed} tr={tr} /></dd>
      <dt>{feed.kind === "local" ? tr("数据时间", "Data time") : tr("订阅最近接收", "Last subscription input")}</dt><dd>{feed.as_of_ns ? timestamp(feed.as_of_ns, language) : tr("暂无记录", "No observation")}</dd>
    </dl>
    {feed.readers?.length ? <ReaderDetails rows={feed.readers} tr={tr} language={language} now={now} /> : null}
    {row.accounts
      .filter(a => !feed.readers?.some(r => r.account === a.name))
      .map(a => <p className="md-note" key={a.name}>{a.name} · {a.reader_offline
        ? label("READER_OFFLINE", tr)
        : tr("暂无匹配的行情记录，时效未知。", "No matching feed evidence. Freshness unknown.")}</p>)}
  </>;
}

export function VenueMark({ venue }: { venue: string }) {
  return <span className="md-mark" aria-hidden="true">
    {venue === "Binance" ? <svg viewBox="0 0 24 24" fill="var(--logo)">
      <path d="m12 1 7.5 7.5-2.8 2.8L12 6.6l-4.7 4.7-2.8-2.8Zm0 22-7.5-7.5 2.8-2.8 4.7 4.7 4.7-4.7 2.8 2.8Z"/>
      <path d="m0 12 2.9-2.9L5.8 12l-2.9 2.9Zm9.1 0L12 9.1l2.9 2.9-2.9 2.9Zm9.1 0 2.9-2.9L24 12l-2.9 2.9Z"/>
    </svg> : venue === "OKX" ? <svg viewBox="0 0 24 24" fill="currentColor">
      <path d="M1 1h7v7H1zm15 0h7v7h-7zM8.5 8.5h7v7h-7zM1 16h7v7H1zm15 0h7v7h-7z"/>
    </svg> : venue === "Polymarket" ? <svg viewBox="0 0 24 24" fill="none" stroke="var(--poly)" strokeWidth="1.8" strokeLinejoin="round">
      <path d="M4 6.5 20 2v20L4 17.5zm0 0L20 12 4 17.5"/>
    </svg> : venue === "Bybit" ? <span>B<span className="md-bybit">Y</span></span>
      : venue.slice(0, 2).toUpperCase()}
  </span>;
}

function supportText(flag: boolean | null, tr: Translate) {
  return flag === true ? tr("平台支持", "Supported")
    : flag === false ? tr("不支持", "Unsupported") : tr("未知", "Unknown");
}

function Support({ flag, tr }: { flag: boolean | null; tr: Translate }) {
  const text = supportText(flag, tr);
  return <span className="md-support" data-flag={String(flag)} role="img" aria-label={text} title={text}>
    {flag === true ? <Icon name="tick" /> : flag === false ? "—" : "?"}
  </span>;
}

function AccountLink({ row, tr, error }: { row: MarketEntry; tr: Translate; error: string | null }) {
  if (row.kind !== "adapter" || row.operations.LIVE.supported !== true)
    return <span className="md-dash" aria-label={tr("不适用", "Not applicable")}>—</span>;
  const count = row.accounts.length;
  const hidden = error || row.operations.LIVE.reason === "PRIVATE_ACCOUNTS_HIDDEN";
  const reasons = [...new Set(row.accounts.map(a => accountReason(a, tr)))];
  const reason = hidden ? tr("状态未知", "Status unknown") : reasons.length > 1
    ? tr("各账户状态不同", "Status varies") : reasons[0];
  const name = hidden ? tr("查看账户", "Accounts") : !count ? tr("添加账户", "Add account")
    : count === 1 ? row.accounts[0].name : count + tr(" 个账户", " accounts");
  return <>
    <a className="md-account-link" data-add={!hidden && !count} href="#/settings/accounts"
      aria-label={row.venue + " · " + product(row, tr) + " · " + name}>
      <svg width="15" height="15" viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
        <path d={!hidden && !count ? "M3 10h14M10 3v14" : "M13.5 6a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0ZM4 18a6 6 0 0 1 12 0"} />
      </svg>
      <span>{name}</span>
    </a>
    {reason && <small>{reason}</small>}
  </>;
}

const comparisons = ["BACKTEST", "PAPER", "LIVE"] as const;

function recordable(feed: Feed) {
  return feed.kind !== "local" && feed.subscribable === true && feed.fields.length > 0;
}

function knownInstruments(feed: Feed, data: Overview) {
  return [...new Set([
    ...(feed.symbol ? [feed.symbol] : []),
    ...(feed.instruments ?? []).map(i => i.instrument),
    ...(feed.subscriptions ?? []).map(s => s.instrument),
    ...(data.datasets ?? []).filter(d => d.source_id === feed.id).map(d => d.instrument),
  ])].filter(Boolean);
}

function SetupPanel({ row, feeds, tr, language, scope, onCaptures, onLocal, data, now, active, close }: Props & {
  row: MarketEntry; feeds: Feed[]; data: Overview; now: number; tr: Translate; close: (restore: boolean) => void;
}) {
  const panel = useRef<HTMLDialogElement>(null);
  const [sourceId, setSourceId] = useState(scope?.source_id ?? "");
  const feed = sourceId ? feeds.find(f => f.id === sourceId) : feeds.length === 1 ? feeds[0] : undefined;
  const canRecord = feeds.some(recordable);
  const live = row.kind === "adapter" && row.operations.LIVE.supported === true;
  const title = canRecord ? tr("录制设置", "Recording setup") : tr("市场详情", "Market details");

  // Keep the same form mounted across layout changes. Only compact windows
  // need a native modal with focus containment and an inert background.
  useLayoutEffect(() => {
    const el = panel.current!;
    if (active === false) return;
    const compact = window.matchMedia("(max-width: 1080px)");
    function present() {
      el.close();
      if (compact.matches) el.showModal();
      else el.show();
      el.querySelector("button")?.focus({ preventScroll: true });
      if (!compact.matches) el.scrollIntoView({ block: "nearest" });
    }
    present();
    compact.addEventListener("change", present);
    return () => { compact.removeEventListener("change", present); el.close(); };
  }, [active, row.id, scope]);

  useEffect(() => {
    function escape(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.defaultPrevented || !panel.current?.open || document.querySelector("dialog:modal")) return;
      event.preventDefault();
      close(true);
    }
    document.addEventListener("keydown", escape);
    return () => document.removeEventListener("keydown", escape);
  }, [close]);

  return <dialog className="md-detail" ref={panel} aria-labelledby="md-panel-title"
    onCancel={event => { event.preventDefault(); close(true); }}>
    <header>
      <h2 id="md-panel-title">{title}</h2>
      <button type="button" aria-label={tr("关闭", "Close")} onClick={() => close(true)}>
        <svg aria-hidden="true" viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
          <path d="m4 4 12 12M4 16 16 4"/>
        </svg>
      </button>
    </header>
    <div className="md-selection">
      <VenueMark venue={row.venue} />
      <div><strong>{row.venue} · {product(row, tr)}</strong>
        <small>{row.kind === "reference" ? tr("仅供策略参考，不支持在此下单", "Reference only · no order routing")
          : row.kind === "local" ? row.symbol : canRecord ? tr("公开行情，无需交易账户", "Public feed · no account required")
          : tr("暂不支持录制", "Recording unavailable")}</small>
      </div>
    </div>
    {row.kind === "local" && <button className="link" onClick={() => onLocal(row.id.slice("local:".length))}>
      {tr("标的详情与规则版本", "Instrument details and rules")} <Icon name="arrow" />
    </button>}
    {feeds.length > 1 && <label className="md-input">{tr("行情源", "Source")}
      <select value={feed?.id ?? ""} onChange={e => setSourceId(e.currentTarget.value)}>
        <option value="">{tr("请选择", "Choose a source")}</option>
        {feeds.map(f => <option key={f.id} value={f.id}>{f.provider} · {f.name}</option>)}
      </select>
    </label>}
    {feed && recordable(feed) && <FeedControls key={feed.id} feed={feed} language={language}
      initial={scope?.source_id === feed.id ? scope.instrument : ""} reuse={scope?.source_id === feed.id ? scope : undefined}
      known={knownInstruments(feed, data)} fieldLabel={code => label(code, tr)} onCaptures={onCaptures}
      onLocate={() => { if (panel.current?.matches(":modal")) close(false); }} />}
    <details className="md-diagnostics" open={!canRecord}>
      <summary>{tr("市场能力与行情源诊断", "Capabilities and feed diagnostics")}</summary>
      {scope && <small>{tr("资料库标的", "Library instrument")} · {scope.instrument}</small>}
      <table className="md-matrix" aria-label={tr("市场功能", "Market features")}>
        <thead><tr><th>{t(language, "localAction")}</th><th>{tr("支持情况", "Support")}</th><th>{tr("当前状态", "Current status")}</th></tr></thead>
        <tbody>{localOperations.map(key => <tr key={key}>
          <th scope="row">{t(language, "local_" + key)}</th>
          <td data-flag={String(row.operations[key].supported)}>{supportText(row.operations[key].supported, tr)}</td>
          <td><AvailabilityCell row={row} opKey={key} data={data} tr={tr} /></td>
        </tr>)}</tbody>
      </table>
      {live && !data.accounts_error && <AccountDetails row={row} language={language} tr={tr} />}
      {feeds.map(f => <SourceDiagnostics key={f.id} feed={f} row={row} language={language} tr={tr} now={now} />)}
    </details>
  </dialog>;
}

const productOrder = ["SPOT", "PERP", "PREDICTION", "SECURITY", "FX"];
const rank = (key: string) => productOrder.includes(key) ? productOrder.indexOf(key) : productOrder.length;

export function MarketDirectory(props: Props) {
  const { data, language, scope, setScope, local, onLocal, active = true } = props;
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const [search, setSearch] = useState("");
  const [kind, setKind] = useState("");
  const [capability, setCapability] = useState("");
  const [selected, setSelected] = useState("");
  const searchBox = useRef<HTMLInputElement>(null);
  const opener = useRef<HTMLButtonElement | null>(null);
  const list = useRef<HTMLDivElement>(null);
  const restoreFocus = useRef(false);
  const now = Date.now();
  const [, tick] = useState(0);

  // A library action is an explicit request, even if it reuses the same
  // instrument. A refresh is never a request to replace the current draft.
  const [request, setRequest] = useState({ scope, revision: 0 });
  if (scope !== request.scope) setRequest({ scope, revision: request.revision + 1 });
  const feeds = new Map(data?.sources.map(s => [s.id, s]));
  const markets = (data?.markets ?? []).map(row => currentPrices(row, feeds, now));
  const current = markets.find(m => scope ? m.sources.includes(scope.source_id) : m.id === selected);
  const sources = (row: MarketEntry) => row.sources.map(id => feeds.get(id)!);

  useEffect(() => {
    if (!active || local !== null || !data) return;
    const priced = new Set(data.markets.filter(m => m.kind === "adapter" && m.symbol).flatMap(m => m.sources));
    let delay = Infinity;
    for (const feed of data.sources) {
      const visible = current?.sources.includes(feed.id);
      if (!priced.has(feed.id) && !visible) continue;
      for (const reader of feed.readers ?? []) {
        if (visible) delay = Math.min(delay, 1000);
        const { remaining } = readerObservation(reader, now);
        if (remaining && remaining > 0) delay = Math.min(delay, remaining);
      }
    }
    if (!Number.isFinite(delay)) return;
    const timer = window.setTimeout(() => tick(value => value + 1), Math.max(0, now + delay - Date.now()));
    return () => window.clearTimeout(timer);
  }, [active, current, data, local, now]);

  useEffect(() => {
    if (!active || local !== null) return;
    function shortcut(e: KeyboardEvent) {
      if (e.key !== "/" || e.ctrlKey || e.altKey || e.metaKey || document.querySelector("dialog:modal")
        || (e.target instanceof HTMLElement && (e.target.isContentEditable || e.target.matches("input,textarea,select")))) return;
      e.preventDefault();
      searchBox.current?.focus();
    }
    document.addEventListener("keydown", shortcut);
    return () => document.removeEventListener("keydown", shortcut);
  }, [active, local]);

  useLayoutEffect(() => {
    const box = list.current;
    const row = box?.querySelector<HTMLElement>('tr[data-selected="true"]');
    if (!box || !row || !active) return;
    const { top, bottom } = box.getBoundingClientRect();
    const y = top + (box.querySelector("thead")?.clientHeight ?? 0);
    const bounds = row.getBoundingClientRect();
    if (bounds.top < y) box.scrollTop -= y - bounds.top;
    else if (bounds.bottom > bottom) box.scrollTop += bounds.bottom - bottom;
  }, [active, current?.id, scope]);

  useLayoutEffect(() => {
    if (!restoreFocus.current || current || !data) return;
    restoreFocus.current = false;
    const target = opener.current?.isConnected ? opener.current : searchBox.current;
    target?.focus({ preventScroll: true });
  }, [current, data]);

  function close(restore: boolean) {
    restoreFocus.current = restore;
    setSelected("");
    setScope();
  }
  function clearFilters() { setKind(""); setCapability(""); setSearch(""); }
  if (local !== null) return <div className="md-local-view">
    <button className="link" onClick={() => onLocal(null)}>‹ {tr("市场与行情源", "Markets & feeds")}</button>
    <h2>{t(language, "localMarkets")}</h2>
    <LocalMarkets language={language} initialId={local} />
  </div>;
  if (!data) return null;

  const headings = { BACKTEST: tr("回测", "Backtest"), PAPER: tr("模拟", "Paper"), LIVE: tr("实盘", "Live") };
  const products = [...new Set(markets.map(m => m.product))].sort((a, b) => rank(a) - rank(b));
  const query = search.trim().toLowerCase();
  const entries = markets.filter(row => {
    if (kind && row.product !== kind) return false;
    const inputs = sources(row);
    if (capability === "record" && !inputs.some(recordable)) return false;
    if (capability === "reference" && row.kind !== "reference") return false;
    if (comparisons.some(key => capability === key && row.operations[key].supported !== true)) return false;
    return !query || [row.venue, row.symbol, row.product, product(row, tr), row.id,
      ...inputs.flatMap(f => [f.provider, f.name, ...knownInstruments(f, data),
        ...(f.instruments ?? []).flatMap(i => [i.question, i.outcome])])]
      .some(value => value?.toLowerCase().includes(query));
  }).sort((a, b) => rank(a.product) - rank(b.product));
  const placeholder = tr("搜索交易所或已知标的", "Search venue or known instrument");
  const filtered = !!(query || capability || kind);
  const productName = (key: string) => key === "PREDICTION" ? tr("预测", "Prediction") : key === "PERP" ? tr("永续", "Perps") : label(key, tr);
  const diagnostics = tr("市场详情", "Details");
  return <div className="md-directory">
    <div className="md-controls">
      <label className="market-search"><Icon name="search" />
        <input type="search" ref={searchBox} placeholder={placeholder} aria-label={placeholder} aria-keyshortcuts="/"
          maxLength={128} value={search} onChange={e => setSearch(e.currentTarget.value)} />
        <kbd aria-hidden="true">/</kbd>
      </label>
      <div className="md-products" role="group" aria-label={tr("产品类型", "Product")}>
        {["", ...products].map(key => <button key={key} aria-pressed={kind === key} onClick={() => setKind(key)}>
          {key ? productName(key) : tr("全部", "All")}
        </button>)}
      </div>
      <select aria-label={tr("筛选能力", "Filter capability")} value={capability} onChange={e => setCapability(e.currentTarget.value)}>
        <option value="">{tr("全部能力", "All capabilities")}</option>
        <option value="record">{tr("可录制", "Recordable")}</option>
        {comparisons.map(key => <option key={key} value={key}>{headings[key]}</option>)}
        <option value="reference">{tr("仅参考", "Reference only")}</option>
      </select>
      <span className="md-count" role="status">{entries.length}{tr(" 个市场", entries.length === 1 ? " market" : " markets")}</span>
    </div>
    {data.discovery_errors.includes("IMPORTS_TRUNCATED") && <p className="md-note">{tr("搜索仅涵盖部分导入标的，完整列表请查看资料库。", "Search covers a subset of imported instruments. See the library for all imports.")}</p>}
    {data.discovery_errors.some(code => code !== "IMPORTS_TRUNCATED") && <p className="md-alert" role="status">{tr("部分行情源未能读取，列表可能不完整。", "Some sources could not be read. The list may be incomplete.")}</p>}
    {data.accounts_error && <p className="md-alert" role="status">{tr("暂时无法读取账户状态，实盘权限未核实。", "Account status unavailable. Live access is unverified.")}</p>}
    {data.local_error && data.local_error !== "LOCAL_MARKETS_NOT_CONFIGURED" && <p className="md-alert" role="status">{t(language, "LOCAL_MARKETS_UNAVAILABLE")}</p>}
    {!current && (selected || scope) && <p className="md-alert" role="status">
      {tr("所选市场已不可用。", "Selected market unavailable.")}
      <button className="link" onClick={() => close(true)}>{tr("清除选择", "Clear selection")}</button>
    </p>}
    <div className="md-content" data-split={!!current}>
      <div className="md-list">
        <div className="md-scroll" ref={list}>
          <table aria-label={tr("市场与行情源", "Markets and feeds")}>
            <colgroup><col className="md-venue-col"/><col/>{comparisons.map(key => <col className="md-check-col" key={key}/>)}
              <col className="md-account-col"/><col className="md-action-col"/></colgroup>
            <thead><tr>
              <th scope="col">{tr("市场", "Market")}</th>
              <th scope="col">{tr("可录制行情", "Recordable fields")}</th>
              {comparisons.map(key => <th scope="col" className="md-check" key={key}>{headings[key]}</th>)}
              <th scope="col" className="md-accounts">{tr("交易账户", "Trading account")}</th>
              <th scope="col" className="md-action"><span className="visually-hidden">{tr("操作", "Actions")}</span></th>
            </tr></thead>
            <tbody>{entries.map(row => {
              const inputs = sources(row);
              const fields = [...new Set(inputs.filter(recordable).flatMap(f => f.fields))];
              const action = fields.length ? tr("录制设置", "Setup") : diagnostics;
              const chosen = current?.id === row.id;
              function choose(button: HTMLButtonElement | null) {
                opener.current = button;
                if (!chosen) { setSelected(row.id); setScope(); }
                else document.querySelector<HTMLButtonElement>("#md-panel-title + button")?.focus();
              }
              return <tr key={row.id} data-selected={chosen} onClick={event => {
                if ((event.target as Element).closest("a,button")) return;
                choose(event.currentTarget.querySelector("button"));
              }}>
                <th scope="row">
                  <button className="md-venue" aria-expanded={chosen} onClick={e => choose(e.currentTarget)}>
                    <VenueMark venue={row.venue} />
                    <span className="md-identity">
                      <strong>{row.kind === "local" ? row.symbol || row.venue : row.venue}</strong>
                      <span>{row.kind === "local" && row.venue + " · "}{product(row, tr)}
                        {row.kind === "reference" && " · " + tr("仅参考", "Reference only")}</span>
                    </span>
                  </button>
                </th>
                <td className="md-fields">{fields.length ? fields.map((f, index) =>
                  <span key={f} className="md-field">{index > 0 && " · "}{label(f, tr)}</span>)
                  : row.kind === "local" ? label("LOCAL", tr) : inputs.some(f => f.subscribable === undefined) ? label("UNKNOWN", tr) : "—"}</td>
                {comparisons.map(key => <td key={key} className="md-check" data-label={headings[key]} data-operation={key}>
                  <Support flag={row.operations[key].supported} tr={tr} />
                </td>)}
                <td className="md-accounts"><AccountLink row={row} tr={tr} error={data.accounts_error} /></td>
                <td className="md-action"><button onClick={e => choose(e.currentTarget)} aria-expanded={chosen}
                  aria-label={action + " · " + row.venue + " · " + product(row, tr)}>
                  <svg width="16" height="16" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" aria-hidden="true">
                    <path d="M2 5h3m5 0h8M2 10h9m5 0h2M2 15h4m5 0h7"/>
                    <circle cx="7.5" cy="5" r="2"/><circle cx="13.5" cy="10" r="2"/><circle cx="8.5" cy="15" r="2"/>
                  </svg>{action}
                </button></td>
              </tr>;
            })}</tbody>
          </table>
          {!entries.length && <div className="md-empty">
            <strong>{filtered ? tr("没有匹配的市场", "No matching markets") : tr("暂无可用市场", "No markets available")}</strong>
            {filtered && <button className="link" onClick={clearFilters}>{tr("清除筛选", "Clear filters")}</button>}
          </div>}
        </div>
        <div className="md-legend">
          {[true, false, null].map(flag => <span key={String(flag)}><Support flag={flag} tr={tr}/>{supportText(flag, tr)}</span>)}
          <span>{tr("实盘仍需账户授权，公开行情可独立录制。", "Live trading requires a grant. Public recording is independent.")}</span>
          <button type="button" className="md-local" onClick={() => onLocal("")}>{t(language, "localMarkets")}<Icon name="arrow" /></button>
        </div>
      </div>
      {current && <SetupPanel {...props} key={current.id + "/" + request.revision} row={current} feeds={sources(current)}
        tr={tr} data={data} now={now} close={close} />}
    </div>
  </div>;
}
