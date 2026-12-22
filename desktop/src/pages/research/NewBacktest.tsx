import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  prepareExample,
  researchActivity,
  researchPending,
  submitExample,
  type OutboxRecord,
} from "../../api";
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
  notify,
}: {
  language: Language;
  onAccepted: (taskId: string) => void;
  notify: (message: string | null) => void;
}) {
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState<"example" | "custom">("example");
  const [busy, setBusy] = useState<null | "prepare" | "submit">(null);
  const [command, setCommand] = useState<string | null>(readStoredCommand);
  const [fault, setFault] = useState<string | null>(null);
  const queryClient = useQueryClient();
  const acceptedRef = useRef(onAccepted);
  acceptedRef.current = onAccepted;

  const activity = useQuery({
    queryKey: ["activity", command],
    queryFn: () => researchActivity(command as string),
    enabled: Boolean(command),
    refetchInterval: command ? 4000 : false,
    retry: false,
  });
  const recovered = useQuery({
    queryKey: ["pending"],
    queryFn: researchPending,
    retry: false,
  });

  useEffect(() => {
    if (!command && recovered.data?.pending.length) {
      const first = recovered.data.pending[0];
      setCommand(first.command_id);
      setFault(first.state === "REJECTED" ? `${first.error ?? "REJECTED"}: ${first.detail ?? ""}` : null);
    }
  }, [command, recovered.data]);

  useEffect(() => {
    try {
      if (command) localStorage.setItem(PENDING_KEY, command);
      else localStorage.removeItem(PENDING_KEY);
    } catch {
      // Persistence is best-effort; the bridge outbox remains authoritative.
    }
  }, [command]);

  useEffect(() => {
    const record = activity.data;
    if (!record || record.command_id !== command) return;
    if (record.state === "ACCEPTED" || record.state === "REJECTED") {
      queryClient.setQueryData<{pending: OutboxRecord[]}>(["pending"], page =>
        page && {pending: page.pending.filter(item => item.command_id !== record.command_id)});
    }
    if (record.state === "ACCEPTED" && record.task_id) {
      setCommand(null);
      setBusy(null);
      setFault(null);
      queryClient.invalidateQueries({ queryKey: ["runs"] });
      acceptedRef.current(record.task_id);
    } else if (record.state === "REJECTED") {
      setBusy(null);
      setFault(`${record.error ?? "REJECTED"}${record.detail ? `: ${record.detail}` : ""}`);
      setCommand(null);
    }
  }, [activity.data, command, queryClient]);

  const run = async () => {
    setFault(null);
    notify(null);
    try {
      setBusy("prepare");
      const prepared = await prepareExample();
      setBusy("submit");
      const record: OutboxRecord = await submitExample(prepared.submit);
      setBusy(null);
      if (record.state === "ACCEPTED" && record.task_id) {
        queryClient.invalidateQueries({ queryKey: ["runs"] });
        acceptedRef.current(record.task_id);
        return;
      }
      setCommand(record.command_id);
      if (record.state === "REJECTED") {
        setFault(`${record.error ?? "REJECTED"}${record.detail ? `: ${record.detail}` : ""}`);
      }
    } catch (error) {
      setBusy(null);
      setFault(String(error));
    }
  };

  const state = activity.data?.state ?? (command ? "UNKNOWN" : null);

  return (
    <div className="new-backtest">
      <button onClick={() => setOpen((value) => !value)}>{t(language, "newBacktest")}</button>
      {open ? (
        <article className="panel" aria-labelledby="new-backtest-title">
          <div className="page-head">
            <h2 id="new-backtest-title">{t(language, "examplePanel")}</h2>
            <button className="ghost" onClick={() => setOpen(false)}>
              {t(language, "dismiss")}
            </button>
          </div>
          <div className="segmented" role="radiogroup" aria-label={t(language, "newBacktest")}>
            {(["example", "custom"] as const).map((name) => (
              <button key={name} role="radio" aria-checked={tab === name} className={tab === name ? "on" : ""}
                      onClick={() => setTab(name)}>
                {t(language, name === "example" ? "exampleTab" : "customTab")}
              </button>
            ))}
          </div>
          {tab === "custom" ? (
            <CustomSetup language={language} pending={command} onPending={setCommand}
              onAccepted={(taskId) => { setOpen(false); acceptedRef.current(taskId); }} />
          ) : (
          <>
          <p className="muted small">{t(language, "exampleNote")}</p>
          <div className="toolbar">
            <button type="button" onClick={run} disabled={busy !== null || Boolean(command)}>
              {t(language, "runExample")}
            </button>
            {busy ? (
              <span role="status" className="muted small">
                {t(language, busy === "prepare" ? "preparing" : "submitting")}
              </span>
            ) : null}
          </div>
          {fault ? (
            <div className="fault" role="alert">
              <p>{t(language, "rejectedNote")}</p>
              <code>{fault}</code>
              <div className="row">
                <span className="muted small">{t(language, "retry")}</span>
                <button type="button" onClick={run} disabled={busy !== null || Boolean(command)}>
                  {t(language, "retry")}
                </button>
              </div>
            </div>
          ) : null}
          {command ? (
            <div className="pending" role="status">
              <p>{t(language, "pendingNote")}</p>
              <dl className="facts">
                <div>
                  <dt>{t(language, "commandId")}</dt>
                  <dd className="mono">{command}</dd>
                </div>
                <div>
                  <dt>{t(language, "quality")}</dt>
                  <dd>{state === "UNKNOWN" ? t(language, "unknownState") : state}</dd>
                </div>
              </dl>
            </div>
          ) : null}
          </>
          )}
        </article>
      ) : null}
    </div>
  );
}
