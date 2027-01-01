import { useEffect, useRef, useState } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { changeImport, FaultError, importFields, listImports, type ImportRow } from "../../api";
import { t, type Language } from "../../i18n";
import "./imports.css";

const pageSize = 12;
const queryOptions = {
  retry: false, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false, networkMode: "always",
} as const;

function Pager({ language, offset, next, go, busy }: {
  language: Language; offset: number; next?: number | null; go: (offset: number) => void; busy: boolean;
}) {
  if (!offset && !next) return null;
  return <div className="import-pages">
    <button type="button" disabled={busy || offset === 0}
      onClick={() => go(Math.max(0, offset - pageSize))}>{t(language, "experimentPrevious")}</button>
    <span>{1 + Math.floor(offset / pageSize)}</span>
    <button type="button" disabled={busy || !next} onClick={() => next && go(next)}>{t(language, "experimentNext")}</button>
  </div>;
}

function Fields({ row, language, busy }: { row: ImportRow; language: Language; busy: boolean }) {
  const [offset, go] = useState(0);
  const fields = useQuery({
    queryKey: ["import-fields", row.receipt_sha256, row.revision, offset],
    queryFn: () => importFields(row.receipt_sha256, offset, pageSize),
    ...queryOptions,
  });
  const label = (key: string) => t(language, key);
  return <>
    {fields.isPending && <p role="status">{label("loading")}</p>}
    {fields.error && <p role="alert">{label("importFieldsUnavailable")}</p>}
    {fields.data && (fields.data.items.length ? <div className="table-wrap">
      <table aria-label={label("importFields")}>
        <thead><tr>
          {["importField", "importUsage", "importPresent", "importMissing", "importNull", "importEmptyValue"].map(key =>
            <th key={key} scope="col">{label(key)}</th>)}
        </tr></thead>
        <tbody>{fields.data.items.map(field =>
          <tr key={field.field}>
            <th scope="row">{field.field}</th>
            <td>{label("import_" + field.usage)}{field.target && <small>{field.target}</small>}</td>
            <td>{field.present}</td><td>{field.missing}</td><td>{field.null}</td><td>{field.empty}</td>
          </tr>)}</tbody>
      </table>
    </div> : <p>{label("importNoFields")}</p>)}
    <Pager language={language} offset={offset} next={fields.data?.next_offset} go={go} busy={busy} />
  </>;
}

export function ImportDetails({ row, language, busy, submit }: {
  row: ImportRow; language: Language; busy: boolean; submit: (row: ImportRow) => void;
}) {
  const [confirm, setConfirm] = useState(false);
  const label = (key: string) => t(language, key);
  const action = label(row.trashed ? "importRestore" : "importMove");
  return <article className="import-details" data-receipt={row.receipt_sha256}>
    <div className="import-heading">
      <div>
        <h2>{row.symbol ?? label("importUnknownSymbol")} <small>{row.format?.toUpperCase()}</small></h2>
        <p>{[row.provider, row.source, row.venue, row.listing].filter(Boolean).join(" · ")}</p>
      </div>
      {!confirm && <button className="ghost" disabled={busy} onClick={() => setConfirm(true)}>{action}</button>}
    </div>
    {confirm && <div className="import-confirm" role="group" aria-label={action}>
      <p>{label(row.trashed ? "importConfirmRestore" : "importConfirmMove")}</p>
      <button className="ghost" disabled={busy} onClick={() => setConfirm(false)}>{label("importCancel")}</button>
      <button className={row.trashed ? "primary" : "danger"} disabled={busy}
        onClick={() => submit(row)}>{action}</button>
    </div>}
    <div className="import-metrics">
      <span>{label("import_" + row.status)}</span>
      <span>{label("importRows")} <strong>{row.rows.toLocaleString("en-US")}</strong></span>
      {row.channels?.length ? <span>{row.channels.join(" / ")} · {label("captureGaps")} {row.gaps ?? "—"}</span> : null}
      <span>{label("importFields")} <strong>{row.field_count}</strong></span>
      <span>{label("import_MAPPED")} <strong>{row.mapped_count}</strong></span>
    </div>
    <details>
      <summary>{label("importDetails")} · {row.receipt_sha256.slice(0, 12)}</summary>
      <dl>{[
        ["importVersion", row.revision], ["importBytes", row.bytes],
        ["importFirst", row.first_ns && row.first_ns + " ns"], ["importLast", row.last_ns && row.last_ns + " ns"],
        ["importOriginal", row.raw_sha256], ["importReceipt", row.receipt_sha256],
      ].map(([key, value]) => <div key={key}><dt>{label(String(key))}</dt><dd>{value ?? "—"}</dd></div>)}</dl>
    </details>
    <Fields row={row} busy={busy} language={language} />
  </article>;
}

// The overview only carries a short import preview. Follow the catalogue cursor,
// keeping earlier pages usable when the register changes or a later read fails.
export async function readImports(trashed: boolean, query: string, signal: AbortSignal) {
  const items = new Map<string, ImportRow>();
  let offset: number | null = 0;
  while (offset !== null) {
    signal.throwIfAborted();
    try {
      const page = await listImports(query, trashed, offset, 50);
      for (const row of page.items) {
        if (items.has(row.receipt_sha256)) return { items, incomplete: true };
        items.set(row.receipt_sha256, row);
      }
      offset = page.next_offset;
    } catch (error) {
      if (!items.size) throw error;
      return { items, incomplete: true };
    }
  }
  return { items, incomplete: false };
}

export function useLibraryImports(active: boolean, trashed: boolean, search: string, close: () => void) {
  const [notice, setNotice] = useState("");
  const [query, setQuery] = useState("");
  const client = useQueryClient();
  const submitted = useRef(false);
  const busy = useIsMutating({ mutationKey: ["import-change"] }) > 0;
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(search), 220);
    return () => window.clearTimeout(timer);
  }, [search]);
  useEffect(() => { setNotice(""); }, [trashed, search]);

  // Keep manual refresh for imports. Rehashing every archived input on the
  // recording timer would be costly. Search also covers indexed field names.
  const enabled = active && !busy;
  const list = useQuery({
    queryKey: ["imports", trashed, ""], enabled, meta: { autoRefresh: enabled },
    queryFn: ({ signal }) => readImports(trashed, "", signal), ...queryOptions,
  });
  const searching = enabled && !!search && query === search;
  const matches = useQuery({
    queryKey: ["imports", trashed, "search", query], enabled: searching, meta: { autoRefresh: searching },
    queryFn: ({ signal }) => readImports(trashed, query, signal), ...queryOptions,
  });

  // Only the confirmed receipt and revision can be changed. On a lost response
  // re-read both views without retrying the write.
  const update = useMutation({
    mutationKey: ["import-change"], networkMode: "always", retry: false,
    mutationFn: (row: ImportRow) => changeImport(row, row.trashed ? "restore" : "trash"),
    onSuccess: row => setNotice(row.trashed ? "importMoved" : "importRestored"),
    onError: error => setNotice(error instanceof FaultError && error.code === "IMPORT_CHANGED"
      ? "importChanged" : "importUnknown"),
    onSettled: () => {
      close();
      submitted.current = false;
      void client.invalidateQueries({ queryKey: ["imports"] });
      void client.invalidateQueries({ queryKey: ["market-overview"] });
    },
  });
  const items = active && !busy && !list.error ? list.data?.items : undefined;
  return {
    busy, notice, items, matches: searching && !matches.error ? matches.data?.items : undefined,
    loading: active && (busy || list.isPending || (!!search && (!searching || matches.isPending))),
    incomplete: active && (list.isError || list.data?.incomplete || (searching && (matches.isError || matches.data?.incomplete))),
    submit(row: ImportRow) {
      if (submitted.current || busy || items?.get(row.receipt_sha256) !== row) return;
      submitted.current = true;
      update.mutate(row);
    },
  };
}
