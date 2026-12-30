import { useEffect, useRef, useState } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { changeImport, FaultError, importFields, listImports, type ImportRow } from "../../api";
import { t, type Language } from "../../i18n";
import { Coverage } from "./MarketFeeds";
import type { Scope } from "../../marketOverview";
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

function ImportDetails({ row, language, busy, submit, open }: {
  open: (scope: Scope) => void;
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
    <Coverage data={{ source_id: row.source_id ?? null, instrument: row.instrument ?? "",
      start_ns: row.first_ns, end_ns: row.last_ns, integrity: row.integrity ?? "UNKNOWN",
      usable: row.usable === true && !row.trashed && row.status === "NORMALIZED" }} language={language} open={open} />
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

export function MarketImports({ language, open, draft }: { draft: string; language: Language; open: (scope: Scope) => void }) {
  const [trashed, setTrashed] = useState(false);
  const [query, setQuery] = useState("");
  const [offset, setOffset] = useState(0);
  const [selected, select] = useState<string>();
  const [notice, setNotice] = useState("");
  const label = (key: string) => t(language, key);
  const client = useQueryClient();
  const submitted = useRef(false);
  const busy = useIsMutating({ mutationKey: ["import-change"] }) > 0;
  const searching = query !== draft;
  useEffect(() => {
    setOffset(0);
    select(undefined);
    const timer = window.setTimeout(() => setQuery(draft), 200);
    return () => window.clearTimeout(timer);
  }, [draft]);
  const list = useQuery({
    queryKey: ["imports", trashed, query, offset],
    queryFn: () => listImports(query, trashed, offset, pageSize),
    enabled: !searching && !busy,
    ...queryOptions,
  });

  function navigate(page = 0) {
    select(undefined);
    setOffset(page);
    setNotice("");
  }

  // Only the confirmed receipt and its exact revision are eligible. Re-read after
  // any outcome, including a lost response, without repeating the mutation.
  const update = useMutation({
    mutationKey: ["import-change"], networkMode: "always", retry: false,
    mutationFn: (row: ImportRow) => changeImport(row, row.trashed ? "restore" : "trash"),
    onSuccess: row => setNotice(row.trashed ? "importMoved" : "importRestored"),
    onError: error => setNotice(error instanceof FaultError && error.code === "IMPORT_CHANGED"
      ? "importChanged" : "importUnknown"),
    onSettled: () => {
      select(undefined);
      setOffset(0);
      submitted.current = false;
      void client.invalidateQueries({ queryKey: ["imports"] });
      void client.invalidateQueries({ queryKey: ["market-overview"] });
    },
  });

  const loading = searching || busy || list.isFetching;
  const items = loading || list.error ? [] : list.data?.items ?? [];
  const chosen = items.find(row => row.receipt_sha256 === selected);
  return <section className="market-imports" aria-label={label("importsTab")}>
    <div className="import-tools">
      <strong>{label("importsTab")}</strong>
      <div className="segmented">
        {[false, true].map(trash => <button key={String(trash)} disabled={busy} aria-pressed={trashed === trash}
          onClick={() => { navigate(); setTrashed(trash); }}>{label(trash ? "importTrash" : "importLibrary")}</button>)}
      </div>
    </div>
    {notice && <p role="status">{label(notice)}</p>}
    {loading ? <p role="status" className="research-prompt">{label("loading")}</p>
      : list.error ? <p role="alert">{label("importUnavailable")}</p>
      : !items.length ? <>
        <p className="research-prompt">{label(query ? "importNoMatch" : trashed ? "importTrashEmpty" : "importEmpty")}</p>
        <Pager language={language} offset={offset} next={null} go={navigate} busy={busy} />
      </> : <div className="import-grid">
        <aside>
          {items.map(row => <button key={row.receipt_sha256} data-receipt={row.receipt_sha256}
            aria-pressed={chosen === row} onClick={() => { select(row.receipt_sha256); setNotice(""); }}>
            <strong>{row.symbol ?? label("importUnknownSymbol")}</strong>
            <small>{row.format?.toUpperCase()}</small>
            <span>{[row.provider, row.source, row.venue].filter(Boolean).join(" · ")}</span>
            <span>{label("import_" + row.status)} · {row.receipt_sha256.slice(0, 12)}</span>
          </button>)}
          <Pager language={language} offset={offset} next={list.data?.next_offset} go={navigate} busy={busy} />
        </aside>
        {chosen ? <ImportDetails open={open} key={chosen.receipt_sha256 + ":" + chosen.revision} row={chosen}
          busy={busy} language={language} submit={row => {
            if (submitted.current || busy || row !== chosen) return;
            submitted.current = true;
            update.mutate(row);
          }} />
          : <p className="research-prompt">{label("importChoose")}</p>}
      </div>}
  </section>;
}
