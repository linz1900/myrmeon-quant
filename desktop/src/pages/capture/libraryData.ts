import { supportsDepth } from "../../marketOverview";
import type { CaptureSummary, ImportRow } from "../../api";
import type { Dataset, Feed, Overview, Scope } from "../../marketOverview";
import { instrumentFormat, verifiedBinding } from "./RecordingShared";

export type LibraryRow = {
  key: string; kind: "capture" | "history" | "import"; id: string;
  trashed?: boolean; capture?: Dataset; history?: CaptureSummary; receipt?: ImportRow;
  source: string; instrument: string; venue: string; feed?: Feed;
  question?: string | null; outcome?: string | null;
  channels: string[]; depth?: number; gaps: number | null;
  start: string | null; end: string | null; integrity: Dataset["integrity"];
  preceding?: { after_ns: string; before_ns: string };
};

const validTime = (value: string | number | null) =>
  (typeof value === "number" ? Number.isSafeInteger(value) : typeof value === "string" && /^-?\d{1,20}$/.test(value))
    ? String(value) : null;

function historicalFields(row: CaptureSummary) {
  const fields: string[] = [];
  if (row.individual_trades) fields.push("INDIVIDUAL_TRADE");
  if (row.aggregate_trades) fields.push("AGGREGATE_TRADE");
  if (row.book_records) fields.push("DEPTH");
  if (row.quotes) fields.push("QUOTE");
  return fields;
}

export function libraryRows(overview?: Overview, history?: CaptureSummary[], imports?: Map<string, ImportRow>, trash?: Dataset[]) {
  const sources = new Map(overview?.sources.map(feed => [feed.id, feed]));
  const rows: LibraryRow[] = [];
  function add(record: LibraryRow) {
    const feed = sources.get(record.source);
    const instrument = feed && verifiedBinding(feed, record.instrument);
    if (feed) record.venue = feed.venue;
    rows.push({ ...record, feed, question: instrument?.question, outcome: instrument?.outcome });
  }
  // Public archives, local Reader histories and import receipts have independent
  // identity domains. Neither a shared ticker nor matching dates prove equality.
  for (const capture of trash ?? overview?.datasets ?? []) {
    if (capture.kind !== "capture" || !capture.capture_id) continue;
    const source = capture.source_id ?? "";
    const key = JSON.stringify([trash ? "trash" : "capture", capture.key, source, capture.instrument, capture.environment, [...capture.channels].sort(),
      capture.channels.includes("DEPTH") ? capture.depth : null, capture.capture_id]);
    add({ key, kind: "capture", trashed: !!trash, capture, id: capture.capture_id, venue: source,
      instrument: capture.instrument, source, channels: capture.channels, depth: capture.depth,
      start: validTime(capture.start_ns), end: validTime(capture.end_ns),
      integrity: capture.integrity, gaps: capture.gaps ?? null });
  }
  for (const item of history ?? []) {
    rows.push({ key: "history:" + item.key, kind: "history", history: item, id: item.capture_id,
      venue: item.venue ?? "", source: item.feed ?? "", instrument: item.instrument ?? "",
      channels: historicalFields(item), start: validTime(item.started_at_ns), end: validTime(item.ended_at_ns),
      integrity: item.verified ? "VERIFIED" : "UNKNOWN", gaps: item.source_gaps ?? null });
  }
  for (const item of imports?.values() ?? []) {
    add({ key: "import:" + item.receipt_sha256, kind: "import", trashed: item.trashed, receipt: item, id: item.receipt_sha256,
      venue: item.venue || item.provider || "", instrument: item.instrument || item.symbol || "",
      source: item.source_id ?? "", start: validTime(item.first_ns), end: validTime(item.last_ns),
      channels: item.channels ?? [], integrity: item.integrity ?? "UNKNOWN", gaps: item.gaps ?? null });
  }
  rows.sort((a, b) => {
    if (a.start === null && b.start !== null) return 1;
    if (b.start === null && a.start !== null) return -1;
    if (a.start && b.start && BigInt(a.start) !== BigInt(b.start)) return BigInt(a.start) > BigInt(b.start) ? -1 : 1;
    return a.key < b.key ? -1 : a.key === b.key ? 0 : 1;
  });
  // Describe only intervals between comparable stored spans. A gap in these
  // bounds is distinct from the feed's own interruption counter.
  const covered = new Map<string, string>();
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i];
    if (row.trashed || !row.feed || !row.instrument || !row.channels.length || row.integrity !== "VERIFIED" ||
        !row.start || !row.end || BigInt(row.start) > BigInt(row.end)) continue;
    const series = JSON.stringify([row.kind, row.source, row.instrument, row.capture?.environment, [...row.channels].sort(),
      row.channels.includes("DEPTH") ? row.depth : null]);
    const last = covered.get(series);
    if (last && BigInt(last) < BigInt(row.start)) row.preceding = { after_ns: last, before_ns: row.start };
    if (!last || BigInt(last) < BigInt(row.end)) covered.set(series, row.end);
  }
  return rows;
}

export function selection(row: LibraryRow): Scope | undefined {
  const { feed, instrument, start, end } = row;
  if (!feed || row.trashed || row.receipt?.trashed || !instrumentFormat(feed.id).pattern.test(instrument)
      || (feed.kind === "local" && feed.symbol !== instrument)) return;
  const scope: Scope = { source_id: feed.id, instrument };
  if (start && end && BigInt(start) >= 0 && BigInt(start) < BigInt(end) && BigInt(end) < 2n ** 63n) {
    return { ...scope, start_ns: start, end_ns: end };
  }
  return scope;
}

// Only the typed import fields with a direct public recording equivalent
// can prefill setup. A snapshot, delta or bar cannot imply a depth or stream.
export function fieldCode(value: string) {
  switch (value) {
    case "Trade": return "TRADE";
    case "Quote": return "QUOTE";
    case "FundingRate": return "FUNDING";
    case "BookDelta": return "BOOK_DELTA";
    case "BookSnapshot": return "BOOK_SNAPSHOT";
    default: return value;
  }
}

export function reuseScope(row: LibraryRow): Scope | undefined {
  const scope = selection(row);
  const { feed } = row;
  const channels = row.receipt ? row.channels.map(fieldCode) : row.channels;
  const depth = channels.includes("DEPTH") ? row.depth : 1;
  if (!scope || !feed?.subscribable || feed.kind === "local" || !channels.length ||
      row.integrity !== "VERIFIED" || row.capture?.recording ||
      (row.receipt && row.receipt.status !== "NORMALIZED") ||
      (feed.product === "PREDICTION" && !verifiedBinding(feed, row.instrument)) ||
      (channels.includes("DEPTH") && !supportsDepth(feed, depth)) || new Set(channels).size !== channels.length ||
      !channels.every(field => feed.fields.includes(field))) return;
  return { ...scope, channels: [...channels], depth };
}

export function reference(row: LibraryRow) {
  // No object spread here. Local aliases, filenames, raw payloads, provider
  // text, account names and transport details do not belong on the clipboard.
  const source = row.feed?.kind !== "local" ? selection(row)?.source_id : undefined;
  const market = source && /^(adapter|reference):[a-z0-9-]+$/.test(source) ? source : null;
  const allowed = /^(QUOTE|TRADE|DEPTH|MARK|FUNDING|INDEX|AGGREGATE_TRADE|INDIVIDUAL_TRADE|BOOK_SNAPSHOT|BOOK_DELTA|Trade|Quote|Bar|BookDelta|BookSnapshot|FundingRate|CorporateAction|CustomObservation)$/;
  const archive = row.history ? row.history.key : row.id;
  return JSON.stringify({
    market, instrument: market ? row.instrument : null,
    environment: row.capture?.environment === "LOOPBACK" ? "LOOPBACK" : row.capture?.environment === "PUBLIC" ? "PUBLIC" : null,
    outcome: market && row.outcome && /^[\p{L}\p{N} ._%+-]{1,96}$/u.test(row.outcome) ? row.outcome : null,
    channels: row.channels.filter(field => allowed.test(field)),
    depth: row.channels.includes("DEPTH") && Number.isSafeInteger(row.depth) ? row.depth : null,
    time_basis: row.capture ? "received_at_ns" : row.history ? "session_ns" : "import_data_ns",
    start_ns: row.start, end_ns: row.end,
    archive: { kind: row.kind, id: /^[a-f0-9]{24,64}$/.test(archive) ? archive : null },
    gaps: Number.isSafeInteger(row.gaps) ? row.gaps : null, interval_before: row.preceding ?? null,
  }, null, 2);
}
