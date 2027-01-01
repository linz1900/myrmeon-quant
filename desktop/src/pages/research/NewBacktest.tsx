import { useCallback, useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  prepareExample,
  researchActivity,
  researchPending,
  submitBacktest,
  type OutboxRecord,
} from "../../api";
import { LocalData } from "./LocalData";
import { CustomSetup } from "./CustomSetup";
import { t, type Language } from "../../i18n";

const PENDING_KEY = "myrmeon.v1.pendingCommand";

function readStoredCommand(): string | null {
  try {
    const value = localStorage.getItem(PENDING_KEY);
    return value && /^desk-[0-9a-f]{32}$/.test(value) ? value : null;
  } catch {
    return null;
  }
}

export function NewBacktest({
  language,
  onAccepted,
  initiallyOpen = false,
  notify,
}: {
  language: Language;
  onAccepted: (taskId: string) => void;
  initiallyOpen?: boolean;
  notify: (message: string | null) => void;
}) {
  const [open, setOpen] = useState(initiallyOpen);
  const [tab, setTab] = useState<"example" | "local" | "custom">("example");
  const [busy, setBusy] = useState<null | "prepare" | "submit">(null);
  const [command, setCommand] = useState<string | null>(readStoredCommand);
  const [fault, setFault] = useState<string | null>(null);
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const after = cursors[cursors.length - 1];
  const queryClient = useQueryClient();
  const acceptedRef = useRef(onAccepted);
  acceptedRef.current = onAccepted;
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const selected = useRef(command);

  const track = useCallback((id: string | null) => {
    selected.current = id;
    setCommand(id);
    setFault(null);
    try {
      if (id) localStorage.setItem(PENDING_KEY, id);
      else localStorage.removeItem(PENDING_KEY);
    } catch {
      // Optional hint. The bridge outbox survives unavailable browser storage.
    }
  }, []);

  const activity = useQuery({
    queryKey: ["activity", command],
    queryFn: () => researchActivity(command as string),
    enabled: !!command && !busy,
    refetchInterval: command && !busy ? 4000 : false,
    retry: false,
  });
  const recovered = useQuery({
    queryKey: ["pending", after],
    queryFn: () => researchPending(after),
    retry: false,
  });

  const resolve = useCallback((record: OutboxRecord) => {
    if (!mounted.current || record.command_id !== selected.current) return;
    if (record.state === "ACCEPTED" && record.task_id) {
      track(null);
      queryClient.invalidateQueries({ queryKey: ["runs"] });
      acceptedRef.current(record.task_id);
    } else if (record.state === "REJECTED" || record.state === "UNSENT") {
      track(null);
      const note = t(language, record.state === "REJECTED" ? "rejectedNote" : "unsentNote");
      setFault([note, record.command_id, record.error, record.detail].filter(Boolean).join(" · "));
    } else {
      return;
    }
    queryClient.invalidateQueries({ queryKey: ["pending"] });
  }, [language, queryClient, track]);

  useEffect(() => {
    if (!busy && activity.data) resolve(activity.data);
  }, [activity.data, busy, command, resolve]);

  const run = async (custom?: Record<string, unknown>, current = () => true) => {
    setFault(null);
    notify(null);
    let record: OutboxRecord;
    try {
      setBusy(custom ? "submit" : "prepare");
      const submit = custom ?? (await prepareExample()).submit;
      if (!mounted.current || !current()) return;
      setBusy("submit");
      record = await submitBacktest(submit, track, () => mounted.current && current());
    } catch (error) {
      // Only preparation and reservation failures reach this path.
      setFault(t(language, "unsentNote") + " " + String(error));
      return;
    } finally {
      setBusy(null);
    }
    resolve(record);
    if (record.state === "PENDING" || record.state === "UNKNOWN") {
      queryClient.invalidateQueries({ queryKey: ["pending"] });
    }
  };

  const page = recovered.data;
  return (
    <div className="new-backtest">
      <button className={open ? "ghost" : "primary"} aria-expanded={open} onClick={() => setOpen((value) => !value)}>{t(language, "newBacktest")}</button>
      {!open && (command || page?.pending.length || recovered.error || page?.invalid) ? (
        <button className="ghost" onClick={() => setOpen(true)}>{t(language, "pendingRuns")}</button>
      ) : null}
      {open ? (
        <article className="panel" aria-labelledby="new-backtest-title">
          <div className="page-head">
            <h2 id="new-backtest-title">{t(language, "examplePanel")}</h2>
            <button className="ghost" onClick={() => setOpen(false)}>
              {t(language, "dismiss")}
            </button>
          </div>
          <div className="segmented" role="radiogroup" aria-label={t(language, "newBacktest")}>
            {(["example", "local", "custom"] as const).map((name) => (
              <button key={name} role="radio" aria-checked={tab === name} className={tab === name ? "on" : ""}
                      disabled={!!busy} onClick={() => setTab(name)}>
                {t(language, name + "Tab")}
              </button>
            ))}
          </div>
          {tab === "local" ? (
            <LocalData language={language} />
          ) : tab === "custom" ? (
            <CustomSetup language={language} blocked={!!command || !!busy} onSubmit={run} />
          ) : (
          <>
          <p className="muted small">{t(language, "exampleNote")}</p>
          <div className="toolbar">
            <button type="button" onClick={() => run()} disabled={busy !== null || Boolean(command)}>
              {t(language, "runExample")}
            </button>
            {busy ? (
              <span role="status" className="muted small">
                {t(language, busy === "prepare" ? "preparing" : "submitting")}
              </span>
            ) : null}
          </div>
          </>
          )}
          {fault && <div className="fault" role="alert">{fault}</div>}
          {command && <div className="pending" role="status">
            {!busy && <p>{t(language, "pendingNote")}</p>}
            <strong>{t(language, "commandId")}</strong> <code>{command}</code>
            {activity.error && <p className="error">{String(activity.error)}</p>}
          </div>}
          {(!!page?.pending.length || !!after || recovered.error || !!page?.invalid) && <section>
            <div className="toolbar">
              <h3>{t(language, "pendingRuns")}</h3>
              <button className="ghost" onClick={() => recovered.refetch()}>{t(language, "refresh")}</button>
            </div>
            {(recovered.error || !!page?.invalid) && <p role="alert">{t(language, "unreadableReceipts")}</p>}
            {page?.pending.map(item => <div className="toolbar" key={item.command_id}>
              <code>{item.command_id}</code> {item.state}
              <button type="button" disabled={!!busy || item.command_id === command}
                onClick={() => track(item.command_id)}>{t(language, "checkRun")}</button>
            </div>)}
            <div className="toolbar">
              {after && <button onClick={() => setCursors(cursors.slice(0, -1))}>{t(language, "experimentPrevious")}</button>}
              {page?.after && <button onClick={() => setCursors([...cursors, page.after])}>{t(language, "experimentNext")}</button>}
            </div>
          </section>}
        </article>
      ) : null}
    </div>
  );
}
