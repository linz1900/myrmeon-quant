import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { localOperations } from "../../api";
import { t, type Language } from "../../i18n";
import { marketOverview, type Feed, type MarketEntry, type Overview, type Scope } from "../../marketOverview";
import { serviceStatusLabel } from "../../personalAccounts";
import { useAutoQuery } from "../../refresh";
import { Icon, LocalMarkets, timestamp } from "../research/LocalMarkets";
import { FeedControls, feedLabel } from "./MarketFeeds";
import "./directory.css";

type Props = {
  language: Language;
  sources: boolean;
  scope?: Scope;
  setScope: (scope?: Scope) => void;
  onCaptures: () => void;
  local: string | null;
  onLocal: (id: string | null) => void;
  onTab: (sources: boolean) => void;
};

type Translate = (zh: string, en: string) => string;
type Tone = "ready" | "limited" | "blocked" | "muted";

const labels: Record<string, [string, string]> = {
  SPOT: ["现货", "Spot"], PERP: ["永续合约", "Perpetuals"], PREDICTION: ["预测市场", "Prediction"],
  SECURITY: ["证券", "Securities"], FX: ["外汇", "FX"],
  TRADE: ["成交", "Trades"], QUOTE: ["报价", "Quotes"], DEPTH: ["盘口", "Depth"],
  MARK: ["标记价格", "Mark"], INDEX: ["指数", "Index"], FUNDING: ["资金费率", "Funding"],
  LOCAL: ["本地数据", "Local data"], FILE: ["文件", "File"], WS: ["WebSocket", "WebSocket"],
  public: ["公开行情", "Public"], reference: ["策略参考", "Reference"], local: ["本地数据", "Local data"],
  adapter: ["交易所", "Exchange"], READY: ["可用", "Available"], FRESH: ["数据有效", "Fresh data"],
  READER_ATTACHED: ["已接入 · 时效待核实", "Linked · freshness unverified"],
  READER_OFFLINE: ["本机未接入", "Reader offline"],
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

function label(code: string, tr: Translate) {
  return Object.hasOwn(labels, code) ? tr(...labels[code]) : feedLabel(code, tr);
}

function Status({ tone, value }: { tone: Tone; value: string }) {
  return <span className="md-status" data-tone={tone}>{value}</span>;
}

type Operation = keyof MarketEntry["operations"];

function accountReason(a: MarketEntry["accounts"][number], tr: Translate) {
  if (!a.configured) return tr("未配置账户凭据", "Credentials missing");
  if (a.service_status === "offline") return tr("本机服务未启动", "Service not running");
  if (a.service_status !== "available" && a.service_status !== "needs_review")
    return serviceStatusLabel(a.service_status, tr("zh","en") === "zh" ? "zh" : "en");
  if (a.send_control === "PARENT_STOP") return label("PARENT_STOP", tr);
  if (a.trading_authorized === false) return tr("本机未授权", "No local grant");
  if (a.trading_authorized !== true) return tr("授权待核实", "Grant unverified");
  if (a.read_status !== "MATCHED") return tr("账户同步待核实", "Sync unverified");
  if (a.reader_offline) return tr("行情接收已断开", "Feed disconnected");
  if (a.send_control !== "AUTHORIZED") return tr("发送权限未确认", "Send access unconfirmed");
  if (a.ready) return tr("新单逐笔核验", "Checked per order");
  return a.reason && Object.hasOwn(labels,a.reason) ? label(a.reason,tr) : tr("账户恢复待核实", "Recovery unverified");
}

function AvailabilityCell({ row, opKey, data, tr }: { row: MarketEntry; opKey: Operation; data: Overview; tr: Translate }) {
  const op = row.operations[opKey];
  if (!op.supported) return <span className="md-unsupported">{tr("不支持", "Unsupported")}</span>;
  const info = (value: string, tone: Tone = "muted") => <Status tone={tone} value={value} />;
  if (row.kind === "adapter") {
    if (opKey === "LIVE") {
      if (data.accounts_error) return info(tr("账户状态读取失败", "Account status unavailable"), "limited");
      if (!row.accounts.length) return info(tr("未配置交易账户", "No account configured"));
      const reasons = new Set(row.accounts.map(a => accountReason(a,tr)));
      if (reasons.size > 1) return info(tr("按账户查看", "Varies by account"));
      if (!row.accounts.every(a => a.ready)) return info(accountReason(row.accounts[0],tr),"limited");
      if (row.symbol && op.reason === "ACCOUNT_RESTRICTED") return info(tr("标的行情缺失或不完整","Market data missing or incomplete"), "limited");
      return info(tr("新单逐笔核验", "Checked per order"), "ready");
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

function product(item: Feed | MarketEntry, tr: Translate) {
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
      <small>{account.configured ? tr("凭据已配置","Credentials configured") : tr("未配置凭据","Credentials missing")}</small>
      <small>{tr("服务", "Service")} · {account.service_status === "needs_review" ? tr("运行中","Running") : serviceStatusLabel(account.service_status, language)}</small>
      <small>{account.read_status === "MATCHED" ? tr("本机同步已核实", "Local sync verified") : tr("本机同步未核实", "Local sync unverified")}
        {" · "}{account.trading_authorized === true ? tr("本机已授权", "Local grant active") :
          account.trading_authorized === false ? tr("本机未授权", "No local grant") : tr("授权未核实", "Grant unverified")}</small>
    </div>)}
  </>;
}

function MarketDetails({ row, feeds, language, tr, onLocal, jump, scope, data }: {
  scope?: Scope; data: Overview;
  row: MarketEntry; feeds: Feed[]; language: Language; tr: Translate;
  onLocal: Props["onLocal"]; jump: (id: string) => void;
}) {
  return <>
    <header>
      <small>{label(row.kind, tr)}</small>
      <h2>{row.symbol || row.venue} <span>{row.symbol && row.venue + " · "}{product(row, tr)}</span></h2>
    </header>
    {scope && <small>{tr("资料库标的", "Library instrument")} · {scope.instrument}</small>}
    <div className="md-scroll">
      <table className="md-matrix" aria-label={tr("市场功能", "Market features")}>
        <thead><tr><th>{t(language, "localAction")}</th><th>{tr("支持情况","Support")}</th><th>{tr("当前状态","Current status")}</th></tr></thead>
        <tbody>{localOperations.map(key => <tr key={key}>
          <th scope="row">{t(language, "local_" + key)}</th>
          <td data-flag={String(row.operations[key].supported)}>{row.operations[key].supported ? tr("支持","Supported") : tr("不支持","Unsupported")}</td>
          <td>{row.operations[key].supported ? <AvailabilityCell row={row} opKey={key} data={data} tr={tr} /> : "—"}</td>
        </tr>)}</tbody>
      </table>
    </div>
    {row.kind === "adapter" && <AccountDetails row={row} language={language} tr={tr} />}
    {row.kind === "local" && <button className="link" onClick={() => onLocal(row.id.slice("local:".length))}>
      {tr("标的详情与规则版本", "Instrument details and rules")} <Icon name="arrow" />
    </button>}
    <div className="md-section"><strong>{t(language, "sourcesTab")}</strong></div>
    {feeds.map(source => <button className="md-related" key={source.id} onClick={() => jump(source.id)}>
      <span>{source.name}</span><FeedState feed={source} tr={tr} /><Icon name="arrow" />
    </button>)}
  </>;
}

function FeedDetails({ feed, data, language, tr, jump, initial, onCaptures }: {
  initial: string; onCaptures: () => void;
  feed: Feed; data: Overview; language: Language; tr: Translate; jump: (id: string) => void;
}) {
  return <>
    <header><small>{label(feed.kind, tr)}</small>
      <h2>{feed.name} <span>{feed.symbol || product(feed, tr)}</span></h2></header>
    <dl>
      <dt>{tr("供应商", "Provider")}</dt><dd>{feed.provider}</dd>
      <dt>{t(language, "marketColumn")}</dt><dd>{feed.venue} · {product(feed, tr)}</dd>
      <dt>{tr("接入方式", "Transport")}</dt><dd>{feed.transport.map(v => label(v, tr)).join(" / ")}</dd>
      <dt>{tr("行情类型", "Fields")}</dt><dd>{feed.fields.map(v => label(v, tr)).join(" · ")}</dd>
      <dt>{tr("状态", "Status")}</dt><dd><FeedState feed={feed} tr={tr} /></dd>
      <dt>{tr("数据时间", "Data time")}</dt><dd>{feed.as_of_ns ? timestamp(feed.as_of_ns, language) : tr("暂无记录", "No observation")}</dd>
    </dl>
    <FeedControls key={feed.id} feed={feed} language={language} initial={initial} onCaptures={onCaptures}
      fieldLabel={code => label(code, tr)} />
    {feed.readers?.map((r, index) => <div className="md-observation" key={index}>
      <div className="md-section"><strong>{r.account} · {r.symbol}</strong></div>
      <dl>
        <dt>{tr("接收器最近更新", "Last reader input")}</dt><dd>{r.last_input_ns ? timestamp(r.last_input_ns, language) : "—"}</dd>
        <dt>{tr("本机传递耗时", "Local delivery")}</dt><dd>{r.delivery_ms === null ? "—" : r.delivery_ms + " ms"}</dd>
        <dt>{tr("累计缺口 / 未补盘口", "Gaps / open book gaps")}</dt><dd>{r.gaps ?? "—"} / {r.open_gaps ?? "—"}</dd>
        <dt>{tr("使用行情的策略", "Strategies using this feed")}</dt><dd>{r.strategies.join(", ") || "—"}</dd>
      </dl>
    </div>)}
    {feed.kind === "reference" && <p className="md-note">{tr("仅供策略获取参考价格，不能通过此来源下单。",
      "Strategies can read reference prices here. This source cannot route orders.")}</p>}
    <div className="md-section"><strong>{tr("关联市场", "Linked markets")}</strong></div>
    {data.markets.filter(m => m.sources.includes(feed.id)).map(m =>
      <button className="md-related" key={m.id} onClick={() => jump(m.id)}>
        <span>{m.venue} · {m.symbol || product(m, tr)}</span><Icon name="arrow" />
      </button>)}
  </>;
}

function DirectoryList({ data, language, sources, tr, onTab, onLocal, scope, onCaptures }: Props & { data: Overview; tr: Translate }) {
  const [search, setSearch] = useState("");
  const [filters, setFilters] = useState({ feed: "", market: "" });
  const kind = sources ? filters.feed : filters.market;
  const [selected, setSelected] = useState({ market: data.markets.find(m => m.sources.includes(scope?.source_id ?? ""))?.id ?? "", feed: scope?.source_id ?? "" });
  const feeds = new Map(data.sources.map(s => [s.id, s]));
  const query = search.trim().toLowerCase();
  const matches = <T extends Feed | MarketEntry>(row: T) => (!kind || row.kind === kind)
    && [row.venue, row.product, product(row, tr), row.id, row.symbol, ...("operations" in row
      ? [...row.accounts.map(a => a.name), ...row.sources.flatMap(id => [feeds.get(id)?.provider, feeds.get(id)?.name])]
      : [row.provider, row.name, ...row.fields.map(f => label(f, tr))])]
      .some(value => value?.toLowerCase().includes(query));
  const markets = data.markets.filter(matches);
  const inputs = data.sources.filter(matches);
  const entries = sources ? inputs : markets;
  const current = sources ? inputs.find(s => s.id === selected.feed) ?? inputs[0]
    : markets.find(m => m.id === selected.market) ?? markets[0];
  const choose = (id: string) => setSelected({ ...selected, [sources ? "feed" : "market"]: id });
  function jump(id: string) {
    setSelected({ ...selected, [sources ? "market" : "feed"]: id });
    setSearch("");
    setFilters({ feed: "", market: "" });
    onTab(!sources);
  }
  const placeholder = tr("搜索场所、标的或供应商", "Search venue, symbol or provider");
  const title = t(language, sources ? "sourcesTab" : "overviewTab");
  return <div className="md-directory">
    <div className="md-controls">
      <label className="market-search"><Icon name="search" />
        <input type="search" placeholder={placeholder} aria-label={placeholder}
          value={search} onChange={e => setSearch(e.currentTarget.value)} />
      </label>
      <select aria-label={tr("筛选类型", "Filter type")} value={kind} onChange={e => setFilters({ ...filters, [sources ? "feed" : "market"]: e.currentTarget.value })}>
        <option value="">{tr("全部类型", "All types")}</option>
        {["adapter", "public", "reference", "local"].filter(k => (sources ? data.sources : data.markets).some(x => x.kind === k))
          .map(k => <option value={k} key={k}>{label(k, tr)}</option>)}
      </select>
      <small aria-live="polite">{entries.length} / {sources ? data.sources.length : data.markets.length}</small>
      {!sources && <button type="button" className="ghost md-local" onClick={() => onLocal("")}>
        {t(language, "localMarkets")}<Icon name="arrow" />
      </button>}
    </div>
    {data.discovery_errors.includes("IMPORTS_TRUNCATED") && <p className="md-note">{tr("仅核验前 50 条导入记录，请按标的缩小范围。", "Only the first 50 imports were checked. Narrow the selection by instrument.")}</p>}
    {data.discovery_errors.some(code => code !== "IMPORTS_TRUNCATED") && <p className="md-alert" role="status">{tr("部分行情源未能读取，列表可能不完整。", "Some sources could not be read. The list may be incomplete.")}</p>}
    {data.accounts_error && !sources && <p className="md-alert" role="status">{tr("暂时无法读取账户状态，实盘权限未核实。", "Account status unavailable. Live access is unverified.")}</p>}
    {data.local_error && <p className={data.local_error === "LOCAL_MARKETS_NOT_CONFIGURED" ? "md-note" : "md-alert"} role="status">
      {t(language, data.local_error === "LOCAL_MARKETS_NOT_CONFIGURED" ? data.local_error : "LOCAL_MARKETS_UNAVAILABLE")}
    </p>}
    {current ? <div className="md-content">
      <div className="md-scroll md-list">
        <table aria-label={title}>
          <thead><tr>
            <th>{sources ? tr("行情源", "Source") : tr("场所 / 标的", "Venue / symbol")}</th>
            {sources ? <>
              <th>{tr("接入方式", "Transport")}</th>
              <th>{tr("行情类型", "Fields")}</th>
              <th>{tr("状态", "Status")}</th>
            </> : localOperations.map(op => <th key={op}>{t(language, "local_" + op)}</th>)}
          </tr></thead>
          <tbody>{entries.map(row => {
            const market = "operations" in row;
            const linked = market && row.kind === "local" ? feeds.get(row.sources[0]) : null;
            return <tr key={row.id} onClick={() => choose(row.id)} data-selected={row === current}>
              <th scope="row">
                <button aria-pressed={row === current} onClick={e => { e.stopPropagation(); choose(row.id); }}>
                  <strong>{market ? row.symbol || row.venue : row.name}</strong>
                  <small>{row.symbol && row.venue + " · "}{product(row, tr)}
                    {row.kind === "reference" ? " · " + label(row.kind, tr) : ""}
                    {linked && " · " + linked.name}
                    {!market && row.symbol && " · " + row.symbol}</small>
                </button>
              </th>
              {market ? localOperations.map(op => <td key={op} data-operation={op}>
                {row.operations[op].supported && <small className="md-supported">{tr("支持", "Supported")}</small>}
                <AvailabilityCell row={row} opKey={op} data={data} tr={tr} />
              </td>) : <>
                <td>{row.transport.map(f => label(f, tr)).join(" / ")}</td>
                <td>{row.fields.map(f => label(f, tr)).join(" · ")}</td>
                <td><FeedState feed={row} tr={tr} /></td>
              </>}
            </tr>;
          })}</tbody>
        </table>
      </div>
      <aside className="md-detail" aria-label={t(language, "localDetails")}>
        {"operations" in current
          ? <MarketDetails row={current} feeds={current.sources.map(id => feeds.get(id)!)} language={language} tr={tr} onLocal={onLocal} jump={jump}
              data={data} scope={scope && current.sources.includes(scope.source_id) ? scope : undefined} />
          : <FeedDetails feed={current} data={data} language={language} tr={tr} jump={jump}
              initial={scope?.source_id === current.id ? scope.instrument : ""} onCaptures={onCaptures} />}
      </aside>
    </div> : <p className="md-note">{tr("没有匹配的记录", "No matching records")}</p>}
    <p className="md-note">{sources
      ? tr("行情源列表来自本机配置和程序支持的接口。刷新不会连接交易所。", "This list uses local configuration and installed interfaces. Refresh does not contact a venue.")
      : tr("待核实表示已支持该功能，尚未确认当前可用。实盘下单仍需逐笔核验。", "Supported features may still need setup or verification. Live orders require individual checks.")}</p>
  </div>;
}

export function MarketDirectory(props: Props) {
  const { language, local, onLocal } = props;
  const tr: Translate = (zh, en) => language === "zh" ? zh : en;
  const auto = useAutoQuery(local === null);
  const query = useQuery({
    queryKey: props.scope ? ["market-overview", props.scope] : ["market-overview"], queryFn: () => marketOverview(props.scope), retry: false, enabled: local === null,
    ...auto,
  });
  if (local !== null) return <div className="md-local-view">
    <button className="link" onClick={() => onLocal(null)}>‹ {t(language, "overviewTab")}</button>
    <h2>{t(language, "localMarkets")}</h2>
    <LocalMarkets language={language} initialId={local} />
  </div>;
  if (query.isError) return <p className="error" role="alert">
    {tr("市场列表读取失败，请刷新重试。", "Could not load markets. Refresh to try again.")}
    {props.scope && <button className="link" onClick={() => props.setScope()}>{tr("清除选择", "Clear selection")}</button>}
  </p>;
  if (!query.data) return <p role="status">{t(language, "loading")}</p>;
  return <DirectoryList {...props} tr={tr} data={query.data} />;
}
