import { invoke } from "@tauri-apps/api/core";
import { capabilityFlags, localOperations } from "./api";

export type Availability = {
  supported: boolean;
  configured: boolean | null;
  authorized: boolean | null;
  ready: boolean | null;
  reason: string;
  next_action?: string;
};

type Account = {
  name: string;
  reader_offline?: boolean | null;
  recent_price?: boolean;
  read_status: string;
  ready: boolean;
  configured: boolean;
  scoped: boolean;
  service_status: string;
  trading_authorized: boolean | null;
  reason: string | null;
  send_control: string | null;
};

type Listing = {
  id: string;
  venue: string;
  product: string;
  symbol: string | null;
};

export type MarketEntry = Listing & {
  period?: { start_ns: string; end_ns: string } | null;
  kind: "adapter" | "local" | "reference";
  operations: Record<typeof localOperations[number], Availability>;
  accounts: Account[];
  sources: string[];
};

export type Reader = {
  account: string; session: number | null; alias: string; symbol: string; channel: string | null;
  strategies: string[]; gaps: number | null; open_gaps: number | null; delivery_ms: number | null;
  reader_input_ns: string | null; received_at_ns: string | null; expires_at_ns: string | null;
  state: "RECENT" | "STALE" | "UNKNOWN" | "GAP" | "PARTIAL";
};
const stamp = (v: unknown) => v === null || (typeof v === "string" && /^[1-9][0-9]{0,18}$/.test(v));
const counter = (n: unknown) => n === null || (Number.isSafeInteger(n) && Number(n) >= 0);
export type Scope = { source_id: string; instrument: string; start_ns?: string; end_ns?: string; channels?: string[]; depth?: number };
export type Stream = Pick<Scope, "source_id" | "instrument"> & { channels: string[]; depth: number };
export type Subscription = Stream & {
  latest?: { channel: string; payload: Record<string, unknown> } | null;
  phase: string; attached: string[]; paused: string[]; last_received_at_ns: number | string | null;
  gaps: number; reconnects: number; events: number; error: string | null; recording: boolean;
  recorded_first_ns?: string | null; recorded_last_ns?: string | null;
  recorded_events: number; recorded_bytes: number; limit_bytes: number; capture_id: string | null;
};
export type Action = "CHECK" | "SUBSCRIBE" | "PAUSE" | "RESUME" | "STOP" | "RECORD" | "STOP_RECORD";

export function sameStream(a: Stream, b: Stream) {
  return a.source_id === b.source_id && a.instrument === b.instrument
    && (!a.channels.includes("DEPTH") || a.depth === b.depth)
    && a.channels.length === b.channels.length && a.channels.every(c => b.channels.includes(c));
}

export async function controlStream(action: Action, stream: Stream, captureId?: string) {
  if (action === "STOP_RECORD" && (!captureId || !/^[a-f0-9]{32}$/.test(captureId))) {
    throw { code: "CAPTURE_CHANGED" };
  }
  const { source_id, instrument, channels, depth } = stream;
  const result = await invoke<Subscription>("market_subscription", {
    input: { source_id, instrument, channels, depth, action, consumer: "desktop",
      ...(action === "STOP_RECORD" ? { expected_capture_id: captureId } : {}) },
  });
  if (!sameStream(stream, result) || !text(result.phase)) throw Error("INVALID_SUBSCRIPTION");
  return result.phase;
}

export type Feed = Listing & {
  instruments?: { instrument: string; question: string | null; outcome: string | null }[];
  readers?: Reader[];
  depths?: number[];
  max_depth?: number | null;
  subscribable?: boolean;
  subscriptions?: Subscription[];
  kind: "public" | "reference" | "local";
  name: string;
  provider: string;
  transport: string[];
  fields: string[];
  status: string;
  as_of_ns: string | null;
};

// Presets are the complete allowlist for older feeds. A published upper
// bound enables intermediate depths without relaxing any other feed.
export function supportsDepth(feed: Feed, depth: number | undefined): depth is number {
  return depth !== undefined && Number.isSafeInteger(depth) && depth > 0 &&
    (feed.max_depth == null ? feed.depths?.includes(depth) === true : depth <= feed.max_depth);
}

const priceChannels = new Set(["QUOTE", "BOOK_SNAPSHOT", "BOOK_DELTA"]);
const toMs = (ns: string) => Number(BigInt(ns) / 1_000_000n);

export function readerObservation(row: Reader, now: number): { age: number; state: Reader["state"]; remaining?: number } {
  const age = row.received_at_ns ? now - toMs(row.received_at_ns) : -1;
  if (row.state !== "RECENT") return { age, state: row.state };
  if (age < 0 || !row.expires_at_ns) return { age, state: "UNKNOWN" };
  const remaining = Math.min(5000 - age, toMs(row.expires_at_ns) - now);
  return { age, state: remaining > 0 ? "RECENT" : "STALE", remaining };
}

// Derive a display copy. Expiry can only narrow the bridge's original assessment.
export function currentPrices(row: MarketEntry, feeds: Map<string, Feed>, now: number): MarketEntry {
  if (row.kind !== "adapter" || !row.symbol || !row.accounts.length) return row;
  const covered = new Set<string>();
  for (const id of row.sources) {
    const feed = feeds.get(id);
    if (feed?.kind !== "public" || feed.venue !== row.venue || feed.product !== row.product
        || (feed.symbol && feed.symbol !== row.symbol)) continue;
    for (const r of feed.readers ?? []) {
      if (r.symbol === row.symbol && r.channel && priceChannels.has(r.channel)
          && readerObservation(r, now).state === "RECENT") covered.add(r.account);
    }
  }
  const accounts = row.accounts.map(account => {
    const recent_price = account.recent_price !== false && covered.has(account.name);
    return account.ready && !recent_price
      ? { ...account, recent_price, ready: false, reason: "NO_RECENT_PRICE" }
      : { ...account, recent_price };
  });
  const live = row.operations.LIVE;
  if (!live.supported || !accounts.some((a, i) => a.ready !== row.accounts[i].ready)) return { ...row, accounts };
  const noPrices = accounts.every(a => a.reason === "NO_RECENT_PRICE");
  const LIVE = { ...live, ready: accounts.some(a => a.ready) ? null : false,
    reason: noPrices ? "NO_RECENT_PRICE" : "MIXED", next_action: noPrices ? "CHECK_FEED" : "CHECK_ACCOUNT" };
  return { ...row, accounts, operations: { ...row.operations, LIVE } };
}

export type Dataset = {
  environment?: "PUBLIC" | "LOOPBACK";
  kind: "capture" | "import"; source_id: string | null; instrument: string;
  start_ns: string | null; end_ns: string | null; integrity: "VERIFIED" | "INVALID" | "UNKNOWN";
  key?: string; revision?: string;
  gaps: number | null; events: number; capture_id?: string; receipt_sha256?: string;
  channels: string[]; recorded_bytes?: number; limit_bytes?: number; recording?: boolean;
  depth?: number; usable: boolean;
};

export type Overview = {
  datasets?: Dataset[];
  schema: "market-overview/1";
  markets: MarketEntry[];
  sources: Feed[];
  local_error: string | null;
  accounts_error: string | null;
  discovery_errors: string[];
};

const text = (v: unknown) => typeof v === "string" && v.trim().length > 0;
const strings = (v: unknown) => Array.isArray(v) && v.every(text);
const optional = (v: unknown) => v === null || text(v);
const flag = (v: unknown) => v === null || typeof v === "boolean";
const listing = (row: Listing) => row && text(row.id) && text(row.venue) && text(row.product) && optional(row.symbol);

function validStreams(feed: Feed) {
  if (feed.max_depth != null && (!Number.isSafeInteger(feed.max_depth) || feed.max_depth < 1)) return false;
  if (feed.subscribable && (feed.kind === "local" || !Array.isArray(feed.depths)
      || !feed.depths.every(d => Number.isSafeInteger(d) && d > 0))) return false;
  if (feed.instruments !== undefined && (!Array.isArray(feed.instruments) ||
      !feed.instruments.every(i => i && text(i.instrument) && optional(i.question) && optional(i.outcome)))) return false;
  return feed.subscriptions === undefined || (Array.isArray(feed.subscriptions) && feed.subscriptions.every(s =>
    s && s.source_id === feed.id && text(s.instrument) && text(s.phase)
    && Number.isSafeInteger(s.depth) && s.depth > 0 && strings(s.channels) && s.channels.length > 0
    && strings(s.attached) && strings(s.paused) && typeof s.recording === "boolean"
    && [s.gaps, s.reconnects, s.events, s.recorded_events, s.recorded_bytes, s.limit_bytes].every(counter)
    && [s.recorded_first_ns, s.recorded_last_ns].every(v => v == null || stamp(v))
    && (s.last_received_at_ns == null || /^\d{1,19}$/.test(String(s.last_received_at_ns)))));
}

function validMarket(m: MarketEntry, feeds: Set<string>) {
  return listing(m) && ["adapter", "reference", "local"].includes(m.kind)
    && strings(m.sources) && m.sources.every(source => feeds.has(source))
    && Array.isArray(m.accounts) && m.accounts.every((a: Account) =>
      a && text(a.name) && text(a.read_status) && text(a.service_status)
      && [a.ready, a.configured, a.scoped].every(v => typeof v === "boolean")
      && (a.recent_price === undefined || typeof a.recent_price === "boolean")
      && (!a.ready || (a.trading_authorized === true && a.send_control === "AUTHORIZED" && a.read_status === "MATCHED" && a.service_status === "available"))
      && flag(a.trading_authorized) && optional(a.send_control) && optional(a.reason))
    && (m.kind === "adapter" || m.accounts.length === 0)
    && localOperations.every(key => {
      const op = m.operations?.[key];
      return op && typeof op.supported === "boolean" && text(op.reason)
        && capabilityFlags.every(field => flag(op[field]))
        && (op.ready !== true || (op.supported && op.configured !== false && op.authorized !== false))
        && (key !== "LIVE" || (m.kind === "adapter" ? op.ready !== true ||
          (op.authorized === true && m.accounts.length > 0 && m.accounts.every(a => a.ready))
          : !op.supported && !op.ready && !op.authorized));
    });
}

// A failed refresh must never leave a previous account's availability on screen.
export async function marketOverview(input?: Scope): Promise<Overview> {
  // Recording choices belong to the form. The directory accepts an identity and optional time range only.
  const selection = input && { source_id: input.source_id, instrument: input.instrument,
    ...(input.start_ns && input.end_ns ? { start_ns: input.start_ns, end_ns: input.end_ns } : {}) };
  const data = await invoke<Overview>("market_overview", selection ? { input: selection } : undefined);
  if (data?.schema !== "market-overview/1" || !optional(data.local_error) || !optional(data.accounts_error) || !strings(data.discovery_errors)
      || (data.datasets !== undefined && (!Array.isArray(data.datasets) || !data.datasets.every(d =>
        d && ["capture", "import"].includes(d.kind) && optional(d.source_id) && typeof d.instrument === "string"
        && (d.environment === undefined || d.environment === "PUBLIC" || d.environment === "LOOPBACK")
        && strings(d.channels) && [d.start_ns, d.end_ns].every(v => v === null || /^-?\d{1,19}$/.test(v))
        && typeof d.usable === "boolean" && (!d.usable || d.integrity === "VERIFIED"))))
      || !Array.isArray(data.markets) || !Array.isArray(data.sources)
      || !data.sources.every((s: Feed) => listing(s) && validStreams(s) && ["public", "reference", "local"].includes(s.kind)
        && (s.readers === undefined || (Array.isArray(s.readers) && s.readers.every((r: Reader) =>
          r && text(r.account) && text(r.symbol) && text(r.alias) && optional(r.channel) && strings(r.strategies)
          && [r.gaps, r.open_gaps, r.delivery_ms, r.session].every(counter)
          && [r.reader_input_ns, r.received_at_ns, r.expires_at_ns].every(stamp)
          && ["RECENT", "STALE", "UNKNOWN", "GAP", "PARTIAL"].includes(r.state)
          && (r.state !== "RECENT" || (r.channel && r.received_at_ns && r.expires_at_ns)))))
        && text(s.name) && text(s.provider) && text(s.status) && strings(s.transport) && strings(s.fields)
        && (s.as_of_ns === null || (typeof s.as_of_ns === "string" && /^\d{1,19}$/.test(s.as_of_ns))))) {
    throw Error("INVALID_MARKET_DIRECTORY");
  }
  const feeds = new Set(data.sources.map(s => s.id));
  if (input && !data.markets.some(m => m.symbol === input.instrument && m.sources.includes(input.source_id))) {
    throw Error("MISSING_MARKET_SELECTION");
  }
  if (feeds.size !== data.sources.length || !data.markets.every(m => validMarket(m, feeds))
      || new Set(data.markets.map(m => m.id)).size !== data.markets.length) {
    throw Error("INVALID_MARKET_DIRECTORY");
  }
  return data;
}
