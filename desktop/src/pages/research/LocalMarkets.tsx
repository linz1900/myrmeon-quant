import { useEffect, useRef, useState } from "react";
import {
  capabilityFlags, FaultError, localMarketCapabilities, localOperations, type LocalCapabilities,
} from "../../api";
import { t, type Language } from "../../i18n";

export type Market = LocalCapabilities["markets"][number];
type View = { state: "pending" } | { state: "failed"; error: string }
  | { state: "shown"; snapshot: LocalCapabilities; selected: string; changed: boolean };

const paths = {
  spot: "M16 9a6 6 0 1 1-12 0 6 6 0 0 1 12 0ZM19 9a6.5 6.5 0 1 1-9 9M8 9h4",
  security: "M5 6v12M3 9h4v5H3zM12 2v18M10 6h4v9h-4zM19 8v14M17 11h4v7h-4z",
  fx: "M3 8h17l-4-4M21 16H4l4 4",
  search: "M17 10a7 7 0 1 1-14 0 7 7 0 0 1 14 0ZM15 15l6 6",
  refresh: "M20 10a8 8 0 1 0-1 6M20 4v6h-6",
  tick: "m5 12 4 4L19 6",
  minus: "M5 12h14",
  arrow: "m9 6 6 6-6 6",
  lock: "M5 10h14v11H5zM8 10V7a4 4 0 1 1 8 0v3M12 14v3",
  OBSERVE: "M2 12h5l3-8 4 16 3-8h5",
  BACKTEST: "M3 11a9 9 0 1 1 2 7M3 5v6h6M12 7v5l3 2",
  PAPER: "M5 3h10l4 4v14H5zM14 3v5h5M9 12h6M9 16h4",
  LIVE: "M9 15a4 4 0 0 1 0-6M15 9a4 4 0 0 1 0 6M6 19a9 9 0 0 1 0-14M18 5a9 9 0 0 1 0 14M12 12h.1",
};

export function Icon({ name }: { name: keyof typeof paths }) {
  return <svg aria-hidden="true" viewBox="0 0 24 24" width="18" height="18" fill="none"
    stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
    <path d={paths[name]} />
  </svg>;
}

export function assetClass(market: Market) {
  if (market.model === "cash-spot/1") return "spot";
  if (market.model === "cash-fx/1") return "fx";
  if (market.model === "cash-security/1") return "security";
  return null;
}

export function symbol(market: Market) {
  return assetClass(market) === "security" ? market.base : market.base + "/" + market.quote;
}

export function needsListing(market: Market, rows: Market[]) {
  return rows.some(other => other !== market && symbol(other) === symbol(market)
    && other.venue === market.venue && other.data_source === market.data_source);
}

export function matchesSearch(market: Market, query: string) {
  const key = query.trim().toLowerCase();
  return [symbol(market), market.base + market.quote, market.base + "/" + market.quote,
    market.venue, market.native, market.listing, market.id, market.name, market.provider, market.data_source]
    .some(value => value?.toLowerCase().includes(key));
}

export function discoveryError(error: unknown) {
  const code = error instanceof FaultError ? error.code : "";
  return ["LOCAL_MARKETS_NOT_CONFIGURED", "LOCAL_MARKETS_INVALID", "LOCAL_MARKETS_STALE"]
    .includes(code) ? code : "LOCAL_MARKETS_UNAVAILABLE";
}

export function timestamp(ns: string, language: Language) {
  const value = BigInt(ns);
  if (value < 1_000_000_000n) return "T + " + ns + " ns";
  return new Intl.DateTimeFormat(language === "zh" ? "zh-CN" : "en-GB", {
    day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit",
    second: "2-digit", hourCycle: "h23", timeZone: "UTC",
  }).format(Number(value / 1_000_000n)) + " UTC";
}

function Details({ snapshot, market, language }: {
  snapshot: LocalCapabilities; market: Market; language: Language;
}) {
  const label = (key: string) => t(language, key);
  return <details className="market-details">
    <summary><Icon name="arrow" />{label("localDetails")}</summary>
    <div className="table-wrap">
      <table aria-label={label("localDetails")}>
        <thead><tr>
          <th scope="col">{label("localAction")}</th>
          {capabilityFlags.map(key => <th key={key} scope="col">{label("local_" + key)}</th>)}
        </tr></thead>
        <tbody>{localOperations.map(name => <tr key={name}>
          <th scope="row">{label("local_" + name)}</th>
          {capabilityFlags.map(key => {
            const value = market.operations[name][key];
            return <td key={key} data-value={value}>
              <span role="img" aria-label={label(value ? "localYes" : "localNo")}>
                <Icon name={value ? "tick" : "minus"} />
              </span>
            </td>;
          })}
        </tr>)}</tbody>
      </table>
    </div>
    <dl>
      {[
        ["localListing", market.listing], ["localId", market.id],
        ["localNative", market.native ?? "—"], ["localTerms", market.model + " (v" + market.revision + ")"],
        ["localTime", market.as_of_ns + " ns"], ["localCatalogHash", snapshot.catalog_sha256],
        ["localCapabilityHash", snapshot.capabilities_sha256], ["localTermsHash", market.terms_sha256],
      ].map(([key, value]) => <div key={key}><dt>{label(key)}</dt><dd>{value}</dd></div>)}
    </dl>
  </details>;
}

export function LocalMarkets({ language, initialId }: { language: Language; initialId?: string }) {
  const [view, setView] = useState<View>({ state: "pending" });
  const [search, setSearch] = useState("");
  const request = useRef(0);
  const label = (key: string) => t(language, key);

  async function read(previous?: Extract<View, { state: "shown" }>) {
    const id = ++request.current;
    setView({ state: "pending" });
    try {
      let snapshot: LocalCapabilities;
      let changed = false;
      try {
        snapshot = await localMarketCapabilities(previous?.snapshot.capabilities_sha256);
      } catch (error) {
        if (id !== request.current) return;
        if (!previous || !(error instanceof FaultError) || error.code !== "LOCAL_MARKETS_STALE") throw error;
        // Only discovery may retry without the old digest. Never reuse a stale selection.
        changed = true;
        setSearch("");
        snapshot = await localMarketCapabilities();
      }
      if (id !== request.current) return;
      const selected = previous && !changed ? previous.selected
        : !previous && snapshot.markets.some(m => m.id === initialId) ? initialId! : snapshot.markets[0].id;
      setView({ state: "shown", snapshot, selected, changed });
    } catch (error) {
      if (id !== request.current) return;
      setView({ state: "failed", error: discoveryError(error) });
    }
  }

  // Closing the panel cancels any pending result and its possible follow-up read.
  useEffect(() => {
    const timer = window.setTimeout(() => void read(), 0);
    return () => { request.current++; window.clearTimeout(timer); };
  }, []);

  const reload = <button type="button" className="market-reload" disabled={view.state === "pending"}
    onClick={() => {
      if (view.state === "failed") setSearch("");
      void read(view.state === "shown" ? view : undefined);
    }}><Icon name="refresh" />{label("localReload")}</button>;

  if (view.state !== "shown") {
    return <section className="local-markets market-empty" aria-label={label("localMarkets")}>
      <p role="status">{label(view.state === "pending" ? "loading" : view.error)}</p>
      {reload}
    </section>;
  }

  const markets = view.snapshot.markets;
  const matches = markets.filter(m => matchesSearch(m, search));
  const market = matches.find(m => m.id === view.selected) ?? matches[0];
  const group = market && assetClass(market);
  const caption = label("localSearch");
  return (
    <section className="local-markets" aria-label={label("localMarkets")}>
      <aside className="market-browser">
        <label className="market-search">
          <Icon name="search" />
          <input type="search" aria-label={caption} placeholder={caption}
            value={search} onChange={event => setSearch(event.currentTarget.value)} />
        </label>
        <div className="market-list">
          {matches.map(m => {
            const kind = assetClass(m);
            const same = needsListing(m, markets);
            return <button key={m.id} type="button" data-market-id={m.id} aria-pressed={market === m}
              onClick={() => setView({ ...view, selected: m.id, changed: false })}>
              <span className="market-mark" data-asset={kind}><Icon name={kind ?? "OBSERVE"} /></span>
              <span>{symbol(m)}</span>
              <span>{m.venue}{same ? " / " + m.listing : ""}{m.data_source && <><br />{m.data_source}</>}</span>
            </button>;
          })}
        </div>
      </aside>
      {market ? <div className="market-view" data-market-id={market.id}>
        <div className="market-heading">
          <div>
            <h2>{symbol(market)}{group === "security" && <small>{market.quote}</small>}</h2>
            <p>{market.venue}{market.data_source && <span>{market.provider} · {market.data_source}</span>}{group && <span>{label("local_" + group)}</span>}</p>
            {view.changed && <p role="status">{label("localSettingsChanged")}</p>}
          </div>
          {reload}
        </div>
        <div className="market-modes">
          {localOperations.map(name => {
            const op = market.operations[name];
            return <div key={name} data-operation={name}>
              <Icon name={name} />
              <div>
                <strong>{label("local_" + name)}</strong>
                {name === "OBSERVE" && <span>{timestamp(market.as_of_ns, language)}</span>}
              </div>
              <div className="market-result" data-state={op.ready ? "ready" : op.supported ? "off" : "locked"}>
                <Icon name={op.ready ? "tick" : op.supported ? "minus" : "lock"} />
                {label("local_" + op.reason)}
              </div>
            </div>;
          })}
        </div>
        <div className="market-foot">
          <Details market={market} snapshot={view.snapshot} language={language} />
          <span>{label(market.data_source ? "localTab" : "localScope")}</span>
        </div>
      </div> : <div className="market-empty"><p role="status">{label("localNoResults")}</p>{reload}</div>}
    </section>
  );
}
