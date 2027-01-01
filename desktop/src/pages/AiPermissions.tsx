import { useCallback, useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { t, type Language } from "../i18n";

type Capabilities = { research: boolean; paper: boolean; live_proposal: boolean; live_read: boolean };
type AiPermissionsState = Capabilities & {
  revision: string;
  configured: boolean;
  migration_required: boolean;
};

const EMPTY: Capabilities = { research: false, paper: false, live_proposal: false, live_read: false };

const names: [keyof Capabilities, string][] = [
  ["research", "aiAccessNameResearch"],
  ["paper", "aiAccessNamePaper"],
  ["live_proposal", "aiAccessNameLive"],
  ["live_read", "aiAccessNameRead"],
];

type Connection = {
  status: "RECENT" | "ABSENT" | "STALE" | "RECONNECT_AFTER_UPGRADE" | "UNVERIFIED";
  installed_version: string | null;
  connected_version: string | null;
  same_slot: boolean | null;
  observed_at_ms: number | null;
  expires_at_ms: number | null;
  effective_scopes: string[] | null;
};

function ConnectionStatus({ language, saving }: { language: Language; saving: boolean }) {
  const zh = language === "zh";
  const { data, isFetching, isError, refetch } = useQuery({
    queryKey: ["settings", "ai-connection"],
    queryFn: () => invoke<Connection>("ai_connection_get"),
    enabled: !saving, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const loading = saving || isFetching;
  const report = loading || isError ? undefined : data;
  const expires = report?.expires_at_ms;
  // Stop displaying an effective grant when the observation or grant expires,
  // including when auto refresh is off or this tab was in the background.
  const [, tick] = useState(0);
  useEffect(() => {
    if (!expires || !Number.isSafeInteger(expires)) return;
    const update = () => tick(n => n + 1);
    const timer = window.setTimeout(update, Math.max(0, expires - Date.now()));
    document.addEventListener("visibilitychange", update);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", update);
    };
  }, [expires]);

  const current = report?.status === "RECENT" && report.same_slot === true &&
    typeof expires === "number" && Number.isSafeInteger(expires) && expires > Date.now();
  const changed = report?.status === "RECONNECT_AFTER_UPGRADE" || report?.same_slot === false;
  const unknown = zh ? "未确认" : "Unconfirmed";
  const status = loading ? t(language, "loading")
    : changed ? (zh ? "安装版本已切换，请重新连接" : "Installation changed. Reconnect the Agent.")
    : current ? (zh ? "近期有连接记录" : "Recent MCP activity")
    : report?.status === "ABSENT" ? (zh ? "暂无连接记录" : "No connection recorded")
    : report?.status === "STALE" || report?.status === "RECENT"
      ? (zh ? "连接记录已过期" : "Connection record expired")
      : (zh ? "无法核实连接状态" : "Connection unverified");
  const scopes = current && !changed ? report.effective_scopes : null;
  const scopeLabels = Array.isArray(scopes) && scopes.every(scope => Object.hasOwn(EMPTY, scope))
    ? names.filter(([key]) => scopes.includes(key)).map(([, key]) => t(language, key)) : null;
  const at = report?.observed_at_ms;
  return (
    <section className="ai-connection" aria-label={zh ? "Agent 连接" : "Agent connection"}>
      <div className="page-head">
        <h3>{zh ? "Agent 连接" : "Agent connection"}</h3>
        <button type="button" className="ghost" onClick={() => void refetch()} disabled={loading}>
          {zh ? "重新检查连接" : "Check connection again"}
        </button>
      </div>
      <p role="status" className={changed ? "warn-text" : "secondary"}>{status}
        {at != null && Number.isSafeInteger(at) && <span className="small"> · {zh ? "上次活动 " : "Last activity "}
          {new Date(at).toLocaleString(zh ? "zh-CN" : "en-US")}</span>}
      </p>
      {!loading && <>
        <dl className="ai-connection-facts">
          <div><dt>{zh ? "当前安装版本" : "Installed build"}</dt><dd>{report?.installed_version ?? unknown}</dd></div>
          <div><dt>{zh ? "上次连接版本" : "Last connected build"}</dt><dd>{report?.connected_version ?? unknown}</dd></div>
          <div><dt>{zh ? "安装槽位" : "Install slot"}</dt><dd>{report?.same_slot === true
            ? (zh ? "一致" : "Matches") : report?.same_slot === false ? (zh ? "不一致" : "Different") : unknown}</dd></div>
          <div><dt>{zh ? "连接有效权限" : "Effective scopes"}</dt><dd>{scopeLabels === null ? unknown
            : scopeLabels.join(zh ? "、" : ", ") || (zh ? "无" : "None")}</dd></div>
        </dl>
        {(!current || changed) && <p className="secondary small">{zh
          ? "在 Agent 客户端中重新连接 Myrmeon MCP，再回到这里检查连接。请先核对之前的操作结果，系统不会自动重发。"
          : "Reconnect Myrmeon MCP in your Agent client, then check again here. Verify earlier requests before acting. No writes are replayed."}</p>}
      </>}
    </section>
  );
}

function faultText(error: unknown): string {
  const fault = error as { code?: string; detail?: string; message?: string } | null;
  if (fault && typeof fault === "object") {
    const value = [fault.code, fault.detail].filter(Boolean).join(" · ");
    if (value) return value;
  }
  return String(error);
}

function pick(state: AiPermissionsState): Capabilities {
  const values = { research: state.research, paper: state.paper, live_proposal: state.live_proposal,
    live_read: state.live_read === undefined ? false : state.live_read };
  if (!state.revision || typeof state.revision !== "string" || Object.values(values).some(value => typeof value !== "boolean")) {
    throw new Error("AI_PERMISSIONS_INVALID");
  }
  return values;
}

export function AiPermissionsPanel({ language }: { language: Language }) {
  const [state, setState] = useState<AiPermissionsState | null>(null);
  const [draft, setDraft] = useState<Capabilities | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [errorKey, setErrorKey] = useState("aiAccessLoadFailed");
  const [applied, setApplied] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const next = await invoke<AiPermissionsState>("ai_permissions_get");
      setState(next);
      setDraft(pick(next));
    } catch (reason) {
      // A failed read is an error state, never an all-off state that can overwrite
      // the operator's file.
      setState(null);
      setDraft(null);
      setErrorKey("aiAccessLoadFailed");
      setError(faultText(reason));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const save = async (next: Capabilities) => {
    if (!state || !draft || saving) return;
    const previous = draft;
    const normalized = { ...next, research: next.paper ? true : next.research };
    setDraft(normalized);
    setSaving(true);
    setError("");
    setApplied(false);
    try {
      await invoke("ai_permissions_set", {
        values: normalized,
        expectedRevision: state.revision,
      });
      const confirmed = await invoke<AiPermissionsState>("ai_permissions_get");
      const actual = pick(confirmed);
      if (names.some(([key]) => actual[key] !== normalized[key])) throw new Error("AI_PERMISSIONS_CHANGED");
      setState(confirmed);
      setDraft(actual);
      setApplied(true);
    } catch (reason) {
      setDraft(previous);
      setErrorKey("aiAccessSaveFailed");
      setError(faultText(reason));
      // A conflict means the old revision is stale. Re-read the actual state so the
      // next action uses the current revision, but keep the error visible.
      try {
        const current = await invoke<AiPermissionsState>("ai_permissions_get");
        setState(current);
        setDraft(pick(current));
      } catch {
        // An unconfirmed write is never replayed. Require a fresh read before editing.
        setState(null);
        setDraft(null);
      }
    } finally {
      setSaving(false);
    }
  };

  const toggle = (key: keyof Capabilities) => {
    if (!draft || saving) return;
    const next = { ...draft, [key]: !draft[key] };
    if (key === "paper" && next.paper) next.research = true;
    if (key === "research" && !next.research) next.paper = false;
    void save(next);
  };

  const labels: [keyof Capabilities, string, string][] = [
    ["research", "aiAccessResearch", "aiAccessResearchHint"],
    ["paper", "aiAccessPaper", "aiAccessPaperHint"],
    ["live_proposal", "aiAccessLiveProposal", "aiAccessLiveProposalHint"],
    ["live_read", "aiAccessLiveRead", "aiAccessLiveReadHint"],
  ];
  const activeNames = draft ? names.filter(([key]) => draft[key]).map(([, key]) => t(language, key)) : [];
  const separator = language === "zh" ? "、" : ", ";

  return (
    <article className="ai-permissions">
      <h2>{t(language, "aiAccessTab")}</h2>
      <p className="secondary">{t(language, "aiAccessIntro")}</p>
      {error ? <p role="alert" className="error">{t(language, errorKey)}{error}</p> : null}
      {loading ? <p role="status" className="muted">{t(language, "loading")}</p> : null}
      {!loading && state === null ? (
        <button type="button" className="ghost" onClick={() => void load()}>{t(language, "refresh")}</button>
      ) : null}
      {!loading && state && draft ? (
        <>
          {state.migration_required ? <p className="warn-block">{t(language, "aiAccessMigration")}</p> : null}
          <div className="ai-switch-list">
            {labels.map(([key, title, hint]) => (
              <label key={key} className="ai-switch-row">
                <input
                  type="checkbox"
                  checked={draft[key]}
                  disabled={saving}
                  aria-label={t(language, title)}
                  aria-describedby={`access-${key}`}
                  onChange={() => toggle(key)}
                />
                <span>
                  <strong>{t(language, title)}</strong>
                  <small id={`access-${key}`}>{t(language, hint)}</small>
                </span>
              </label>
            ))}
          </div>
          <div className="ai-access-summary">
            <p className="secondary small" role="status">
              {saving ? (language === "zh" ? "正在保存…" : "Saving…")
                : activeNames.length === 0 ? t(language, "aiAccessNone")
                : `${t(language, "aiAccessAllowed")}${activeNames.join(separator)}`}
            </p>
            <button type="button" className="ghost" onClick={() => void save(EMPTY)} disabled={saving}>{t(language, "aiAccessAllOff")}</button>
          </div>
          {applied ? <p role="status" className="ok-text small">{t(language, "aiAccessApplied")}</p> : null}
        </>
      ) : null}
      <ConnectionStatus language={language} saving={saving} />
    </article>
  );
}
