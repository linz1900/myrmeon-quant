import { useEffect, useRef, useState } from "react";
import { localMarketCapabilities, runLocalStudy, type LocalCapabilities, type LocalStudy } from "../../api";
import { t, type Language } from "../../i18n";
import { assetClass, discoveryError, Icon, matchesSearch, needsListing, symbol, timestamp, type Market } from "./LocalMarkets";
import "./localData.css";

function instrumentText(market: Market, rows: Market[]) {
  if (needsListing(market, rows)) return symbol(market) + " · " + market.listing;
  return symbol(market);
}

function StudyResult({ result, language }: { result: LocalStudy; language: Language }) {
  const observe = result.operation === "OBSERVE";
  const pending = result.status === "PENDING" || (result.pending ?? 0) > 0;
  const amount = (value: string | null) => value === null ? "—" : value + " " + result.quote;
  const fields = observe ? {
    localSamples: result.samples, localSpread: amount(result.spread),
    localFast: amount(result.ema_fast), localSlow: amount(result.ema_slow),
  } : {
    localPnl: amount(result.pnl), localEquity: amount(result.equity),
    localFees: amount(result.fees), localTrades: result.trades,
    ...(result.realized !== undefined && {
      localRealized: amount(result.realized), localUnrealized: amount(result.unrealized ?? null),
      localOpenCost: amount(result.open_cost ?? null), localPostedFees: amount(result.posted_fees ?? null),
      ...(result.pending_sale_pnl !== "0" && { localPendingSale: amount(result.pending_sale_pnl ?? null) }),
    }),
  };
  return <div className="local-result" role="status">
    <strong>{t(language, observe ? "local_OBSERVE" : pending ? "localStudyPending" : "localComplete")}</strong>
    {!observe && pending && <p>
      {(result.queued ?? 0) > 0 && <span>{t(language, "localQueued")} · {result.queued} </span>}
      {(result.pending ?? 0) > 0 && <span>{t(language, "localPending")} · {result.pending}</span>}
    </p>}
    {(result.omitted ?? 0) > 0 && <p>{t(language, "localMissingValues")} · {result.omitted}</p>}
    <dl>{Object.entries(fields).map(([key, value]) =>
      <div key={key}><dt>{t(language, key)}</dt><dd>{value ?? "—"}</dd></div>)}</dl>
  </div>;
}

// This panel has no command reservation, outbox or automatic study retry.
export function LocalData({ language }: { language: Language }) {
  const [snapshot, setSnapshot] = useState<LocalCapabilities>();
  const [query, setQuery] = useState("");
  const [source, setSource] = useState("");
  const [venue, setVenue] = useState("");
  const [id, setId] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<LocalStudy>();
  const [notice, setNotice] = useState("");
  const serial = useRef(0);
  const label = (key: string) => t(language, key);

  function choose(next?: string) {
    setId(next);
    setResult(undefined);
    setNotice("");
  }

  async function discover(changed = false) {
    const token = ++serial.current;
    choose();
    setQuery("");
    setSource("");
    setVenue("");
    setSnapshot(undefined);
    setBusy(false);
    try {
      const next = await localMarketCapabilities();
      if (serial.current !== token) return;
      setSnapshot(next);
      if (changed) setNotice("localChanged");
    } catch (error) {
      if (serial.current === token) setNotice(discoveryError(error));
    }
  }

  useEffect(() => {
    const timer = window.setTimeout(() => void discover(), 0);
    return () => { serial.current++; window.clearTimeout(timer); };
  }, []);

  const rows = snapshot?.markets ?? [];
  const filtered = rows.filter(m => (!source || (m.data_source ?? "Default") === source)
    && (!venue || m.venue === venue) && matchesSearch(m, query));
  const selected = filtered.find(m => m.id === id);
  async function run(operation: LocalStudy["operation"]) {
    if (busy || !snapshot || !selected?.operations[operation].ready) return;
    const token = ++serial.current;
    setBusy(true);
    setNotice("");
    setResult(undefined);
    try {
      const next = await runLocalStudy(snapshot, selected.id, operation);
      if (serial.current !== token) return;
      if (next.market_id !== selected.id || next.operation !== operation) throw Error();
      setResult(next);
    } catch (error) {
      if (serial.current !== token) return;
      if (discoveryError(error) === "LOCAL_MARKETS_STALE") return void discover(true);
      setNotice("localFailed");
    } finally {
      if (serial.current === token) setBusy(false);
    }
  }

  if (!snapshot) return <div className="toolbar">
    <span role="status">{label(notice || "loading")}</span>
    {notice && <button type="button" className="ghost" onClick={() => void discover()}>{label("localReload")}</button>}
  </div>;

  const filter = (key: "venue" | "data_source", value: string, set: (value: string) => void) => {
    const caption = label(key === "venue" ? "localVenue" : "localSource");
    const options = new Map(rows.map(m => [m[key] ?? "Default", key === "venue" ? m.venue
      : m.data_source ? m.provider + " · " + m.data_source : label("localDefault")]));
    return <label>{caption}
      <select aria-label={caption} value={value} disabled={busy}
        onChange={event => { choose(); set(event.currentTarget.value); }}>
        <option value="">{label("localAll")}</option>
        {[...options].map(([key, text]) => <option key={key} value={key}>{text}</option>)}
      </select>
    </label>;
  };
  return <section className="local-data" aria-label={label("localTab")}>
    <div className="local-filters">
      <label className="market-search"><Icon name="search" />
        <input type="search" autoFocus aria-label={label("localQuery")} placeholder={label("localQuery")}
          disabled={busy} value={query} onChange={event => { choose(); setQuery(event.currentTarget.value); }} />
      </label>
      {filter("data_source", source, setSource)}
      {filter("venue", venue, setVenue)}
    </div>
    {notice && <p role="status">{label(notice)}</p>}
    <div className="local-choices">
      <div className="market-list">
        {filtered.map(m => <button key={m.id} type="button" disabled={busy} data-market-id={m.id}
          aria-pressed={selected === m} onClick={() => choose(m.id)}>
          <span className="market-mark" data-asset={assetClass(m)}><Icon name={assetClass(m) ?? "OBSERVE"} /></span>
          <span>{instrumentText(m, rows)}
            <small>{m.name ?? m.native ?? m.listing}
              {m.name && m.native && m.native.toLowerCase() === query.trim().toLowerCase() && " · " + m.native}
            </small>
          </span>
          <span>{m.data_source ?? label("localDefault")}{m.provider && <small>{m.provider}</small>}</span>
          <span>{m.venue}</span>
        </button>)}
        {!filtered.length && <p className="research-prompt">{label("localNoResults")}</p>}
      </div>
      {!selected ? <p className="research-prompt">{label("localChoose")}</p> :
        <div className="local-selected" data-market-id={selected.id}>
          <h3>{instrumentText(selected, rows)}</h3>
          <p>{selected.provider && selected.provider + " · "}{selected.data_source ?? label("localDefault")}
            {" · "}{selected.venue} · {timestamp(selected.as_of_ns, language)}</p>
          <div className="toolbar">
            {(["OBSERVE", "BACKTEST"] as const).map(op => {
              const state = selected.operations[op];
              return state.ready ? <button key={op} type="button" disabled={busy} data-operation={op}
                className={op === "OBSERVE" ? "ghost" : "primary"} onClick={() => void run(op)}>
                {label(op === "OBSERVE" ? "localView" : "localRun")}
              </button> : <span key={op}>{label("local_" + op)} · {label("local_" + state.reason)}</span>;
            })}
          </div>
          {busy && <span role="status">{label("loading")}</span>}
          {result && <StudyResult result={result} language={language} />}
          <p>{label(selected.operations.BACKTEST.ready ? "localTemporary" : "localPreview")}</p>
        </div>}
    </div>
  </section>;
}
