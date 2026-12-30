import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { t, type Language } from "../i18n";

type Capabilities = { research: boolean; paper: boolean; live_proposal: boolean };
type AiPermissionsState = Capabilities & {
  revision: string;
  configured: boolean;
  migration_required: boolean;
};

const EMPTY: Capabilities = { research: false, paper: false, live_proposal: false };

function faultText(error: unknown): string {
  const fault = error as { code?: string; detail?: string; message?: string } | null;
  if (fault && typeof fault === "object") {
    const value = [fault.code, fault.detail].filter(Boolean).join(" · ");
    if (value) return value;
  }
  return String(error);
}

function pick(state: AiPermissionsState): Capabilities {
  return { research: state.research, paper: state.paper, live_proposal: state.live_proposal };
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
      setState(confirmed);
      setDraft(pick(confirmed));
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
        // Keep the rollback and the original write error as the visible diagnosis.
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
  ];
  const names: [keyof Capabilities, string][] = [
    ["research", "aiAccessNameResearch"],
    ["paper", "aiAccessNamePaper"],
    ["live_proposal", "aiAccessNameLive"],
  ];
  const activeNames = draft ? names.filter(([key]) => draft[key]).map(([, key]) => t(language, key)) : [];
  const allOff = draft !== null && !draft.research && !draft.paper && !draft.live_proposal;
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
                : allOff || activeNames.length === 0 ? t(language, "aiAccessNone")
                : `${t(language, "aiAccessAllowed")}${activeNames.join(separator)}`}
            </p>
            <button type="button" className="ghost" onClick={() => void save(EMPTY)} disabled={saving}>{t(language, "aiAccessAllOff")}</button>
          </div>
          {applied ? <p role="status" className="ok-text small">{t(language, "aiAccessApplied")}</p> : null}
        </>
      ) : null}
    </article>
  );
}
