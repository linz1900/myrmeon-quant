import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { accountIssue, balanceCurrent, observationIssue, observationMatches } from "../accountObservation";
import { accountSetupStart, accountsObservations, accountsRefresh, accountsStatus, operatorContract, type AccountStatus, type PersonalAccountStatus } from "../api";
import { REFRESH_OPTIONS, useAutoQuery, useRefreshSettings, useRefreshVisible } from "../refresh";
import { t, type Language } from "../i18n";
import { serviceQueryNotice, serviceStatusLabel, accountStatusLabel, accountStatusTone, databaseNotice, usePersonalAccountSelection, usePersonalAccounts } from "../personalAccounts";
import { RecoveryLink } from "./lane/ReviewInbox";
import { ServiceBalance, useBalanceCurrent } from "./AccountBalance";
import { AccountRecovery, showServiceCheck } from "./AccountRecovery";
import antLogo from "../assets/brand/ant-256.png";
import wordmark from "../assets/brand/myrmeon-quant-wordmark.svg";
import wordmarkDark from "../assets/brand/myrmeon-quant-wordmark-dark.svg";
import { AiPermissionsPanel } from "./AiPermissions";
import { AccountStop } from "./AccountStop";
import { Icon as MarketIcon } from "./research/LocalMarkets";
import "./settings.css";

type Section = "general" | "access" | "accounts" | "network" | "storage" | "compute" | "about";

const GITHUB_URL = "https://github.com/linz1900/myrmeon-quant";
const RELEASES_URL = "https://github.com/linz1900/myrmeon-quant/releases";

const SECTIONS: [Section, string, string][] = [
  ["general", "general", "M3 6h3m4 0h11M3 17h11m4 0h3M6 4h4v4H6zM14 15h4v4h-4z"],
  ["access", "aiAccessTab", "M12 2 4 5v6c0 5 4 9 8 11 4-2 8-6 8-11V5zM9 12l2 2 4-5"],
  ["accounts", "accounts", "M20 8H5a2 2 0 0 1 0-4h13v4M3 6v12a2 2 0 0 0 2 2h15V8m0 4h-5v4h5"],
  ["network", "network", "M9 3h6v5H9zM3 16h6v5H3zM15 16h6v5h-6zM12 8v4M6 16v-4h12v4"],
  ["storage", "storage", "M4 6a8 3 0 1 0 16 0 8 3 0 1 0-16 0v12a8 3 0 0 0 16 0V6M4 12a8 3 0 0 0 16 0"],
  ["compute", "compute", "M5 5h14v14H5zM9 9h6v6H9zM9 2v3m6-3v3m-6 14v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3"],
  ["about", "about", "M21 12a9 9 0 1 0-18 0 9 9 0 1 0 18 0M12 11v5m0-9v.5"],
];

type Snapshot = {
  proxy: { value: string; source: string };
  data_root: string | null;
  config_root: string | null;
  capture_roots: string[];
  principal: string | null;
  grants: { principal?: string | null; scopes?: string[]; error?: string };
  control_configured: boolean;
};

type StorageConfig = { roots?: Record<string, string>; retention_principals?: string[]; retention_days?: Record<string, number> };

type Resources = {
  cpu: string | null; cores: number | null;
  memory_total: number | null; memory_available: number | null;
  disk_total: number; disk_free: number; disk_path: string;
  capture_disk_path: string | null; capture_disk_total: number | null; capture_disk_free: number | null;
  gpu: { detected: boolean; supported: boolean; in_use: boolean; note_code?: string };
};

type StorageCategory = { kind: string; root: string | null; bytes: number | string | null; files: number | string | null;
  free_bytes: number | string | null; retention_days: number | null; net_growth_bytes_per_s: number | string | null; measured: boolean };

type Storage = { available: boolean; error?: string; detail?: string; usage?: Record<string, unknown>;
  categories?: StorageCategory[];
  config_path: string | null; config_present: boolean; config: StorageConfig | null };
type Probe = {
  reachable: boolean; route: string; source: string; product: string; symbol: string; checked_at_ms: number;
  bid?: string; ask?: string; error?: string;
};

type Build = {
  running: string; selected?: string; selection: "standalone" | "current" | "pending" | "mismatch" | "unknown";
  exe_sha256?: string | null; manifest_sha256?: string | null; zip_sha256?: string | null;
};

function call<T>(method: string, args?: Record<string, unknown>): Promise<T> {
  return invoke(method, args) as Promise<T>;
}

const GB = 1024 ** 3;

function capacity(total: number | null, free: number | null, language: Language, path?: string) {
  return <div className="settings-capacity">
    <span>{bytes(free)} {t(language, "free")} / {bytes(total)}</span>
    {total !== null && total > 0 && free !== null && free >= 0 && free <= total &&
      <meter min={0} max={total} value={total - free} aria-label={t(language, "storageUsed")} />}
    {path && <span className="mono muted">{path}</span>}
  </div>;
}

function marketLabel(product: string | null, language: Language): string {
  if (product === "SPOT") return language === "zh" ? "现货" : "Spot";
  if (product === "PERP") return language === "zh" ? "U 本位合约" : "USD-M futures";
  if (product === "PREDICTION_CLAIM" || product === "PREDICTION") return language === "zh" ? "预测市场" : "Prediction markets";
  return product ?? "—";
}

function errorText(value: unknown): string {
  const fault = value as { code?: string; detail?: string; message?: string } | null;
  if (fault && typeof fault === "object") {
    const detail = [fault.code, fault.detail].filter(Boolean).join(" · ");
    if (detail) return detail;
  }
  return String(value);
}

const SUPPORTED_WALLETS = [
  ["直接 EOA", "Direct EOA", "EOA"],
  ["Polymarket Proxy", "Polymarket Proxy", "POLY_PROXY"],
  ["Safe（单所有者）", "Safe (single owner)", "GNOSIS_SAFE"],
  ["UUPS 充值钱包", "UUPS deposit wallet", "POLY_1271"],
  ["Beacon 充值钱包", "Beacon deposit wallet", "POLY_1271"],
];

function utcText(value: string | number | null | undefined): string {
  if (value === null || value === undefined) return "—";
  const ns = typeof value === "string" ? Number(value) : value;
  if (!Number.isFinite(ns)) return "—";
  return new Date(ns / 1e6).toISOString().replace("T", " ").slice(0, 19) + " UTC";
}

function bytes(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  const units: [number, string][] = [[GB, "GB"], [1024 ** 2, "MB"], [1024, "KB"], [1, "B"]];
  for (const [scale, unit] of units) {
    if (value >= scale) {
      const shown = value / scale;
      return `${shown >= 10 || unit === "B" ? shown.toFixed(0) : shown.toFixed(1)} ${unit}`;
    }
  }
  return "0 B";
}

function PublicProbe({ language }: { language: Language }) {
  // A manual attempt owns its own result. Neither refresh nor reconnect can replay it.
  const probe = useMutation({
    mutationFn: () => call<Probe>("settings_probe"), retry: false, networkMode: "always",
  });
  const zh = language === "zh";
  const result = probe.data;
  const matched = result?.source === "api.binance.com" && result.product === "SPOT"
    && result.symbol === "BTCUSDT" && Number.isSafeInteger(result.checked_at_ms);
  const time = matched ? result.checked_at_ms : probe.submittedAt;
  return <>
    <div className="settings-probe">
      <button className="ghost" onClick={() => probe.mutate()} disabled={probe.isPending}>{t(language, "testPublic")}</button>
      <span className="secondary small">{t(language, "probeScope")}</span>
    </div>
    {probe.isPending ? <p role="status">{zh ? "正在测试…" : "Testing…"}</p>
      : probe.isIdle ? null : <p className={matched && result.reachable ? "ok-text" : "error"} role="status">
        {new Date(time).toLocaleString(zh ? "zh-CN" : "en-US")} · api.binance.com · BTCUSDT ·{" "}
        {!matched ? (zh ? "测试未完成，请重试。" : "Test did not complete. Try again.")
          : <>{result.route} · {result.reachable
            ? t(language, "publicReachable") + " · " + result.bid + " / " + result.ask
            : t(language, "publicUnreachable") + " · " + (result.error ?? "")}</>}
      </p>}
  </>;
}

function BuildFacts({ language }: { language: Language }) {
  // Read the running image and manifest on entry. A balance refresh must not
  // repeatedly hash the desktop and trading service binaries.
  const status = useQuery({ queryKey: ["settings", "build"], queryFn: () => call<Build>("settings_build"),
    retry: false, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false });
  const build = status.isSuccess ? status.data : undefined;
  const zh = language === "zh";
  const unknown = status.isPending ? t(language, "loading") : (zh ? "未知" : "Unknown");
  const selected = build?.selection === "standalone" ? (zh ? "独立运行，无安装选择" : "Standalone, no installed selection")
    : build?.selection === "pending" ? (zh ? "切换待完成，当前选择未核实" : "Switch pending, selection unverified")
    : build?.selected ?? unknown;
  const short = (hash?: string | null) => hash && /^[0-9a-f]{64}$/i.test(hash)
    ? <span className="mono" title={hash}>{hash.slice(0, 12)}</span> : unknown;
  return <>
    <div><dt>{zh ? "运行版本" : "Running version"}</dt><dd className="mono">{build?.running ?? unknown}</dd></div>
    <div><dt>{zh ? "选中版本" : "Selected version"}</dt><dd>{selected}
      {build?.selection === "mismatch" && <span className="warn-text">{zh ? " · 与运行版本不符" : " · Version mismatch"}</span>}
    </dd></div>
    <div><dt>{zh ? "桌面程序 SHA-256" : "Desktop EXE SHA-256"}</dt><dd>{short(build?.exe_sha256)}</dd></div>
    <div><dt>{zh ? "包清单 SHA-256" : "Package manifest SHA-256"}</dt><dd>{short(build?.manifest_sha256)}</dd></div>
    {build?.selection !== "standalone" &&
      <div><dt>{zh ? "安装源 ZIP SHA-256" : "Installed ZIP SHA-256"}</dt><dd>{short(build?.zip_sha256)}</dd></div>}
  </>;
}

function accountMarketName(account: AccountStatus, language: Language) {
  const venue = account.venue === "binance" ? "Binance" : account.venue === "polymarket" ? "Polymarket" : account.venue ?? "—";
  return `${venue} · ${marketLabel(account.product, language)}`;
}

function localService(service: PersonalAccountStatus | undefined, language: Language, pending: boolean) {
  if (!service && !pending) return { tone: "muted", label: language === "zh" ? "状态未知" : "Unknown" };
  // Account-level labels can describe the grant even when there is no service.
  if (service?.service_status === "not_enabled") {
    if (service.detail === "REINITIALIZE_REQUIRED") {
      return { tone: "warn", label: language === "zh" ? "旧版账户待迁移" : "Account migration required" };
    }
    return { tone: "muted", label: serviceStatusLabel(service.service_status, language) };
  }
  return { tone: accountStatusTone(service), label: accountStatusLabel(service, language) };
}

function grantLabel(service: PersonalAccountStatus | undefined, language: Language) {
  if (service?.trading_authorized === true) return language === "zh" ? "已授权" : "Authorized";
  if (service?.trading_authorized === false) return language === "zh" ? "未授权" : "Not authorized";
  return language === "zh" ? "未确认" : "Unconfirmed";
}

export function SettingsPage({ language, onTheme, theme, initialAccounts }: {
  initialAccounts?: boolean; language: Language; theme: string; onTheme: (theme: string) => void;
}) {
  const [section, setSection] = useState<Section>(initialAccounts ? "accounts" : "general");
  const [proxyDraft, setProxyDraft] = useState("");
  const [adding, setAdding] = useState(false);
  const [addForm, setAddForm] = useState({ venue: "binance", product: "SPOT", account: "" });
  const [notice, setNotice] = useState<string | null>(null);
  const [serviceCheck, setServiceCheck] = useState<{ id: string; pending: boolean; failed?: boolean; at?: string }>();
  const [recoveryNotice, setRecoveryNotice] = useState("");
  const [emailCopied, setEmailCopied] = useState(false);
  const queryClient = useQueryClient();
  const refreshSettings = useRefreshSettings();
  const refreshVisible = useRefreshVisible();

  const snapshotAuto = useAutoQuery(true);
  const snapshot = useQuery({ queryKey: ["settings", "snapshot"], queryFn: () => call<Snapshot>("settings_snapshot"), ...snapshotAuto });
  // Accounts poll only while that section is open. External verification (the per-account
  // refresh action) stays a manual, explicit request.
  const accountsAuto = useAutoQuery(section === "accounts");
  const accountStatus = useQuery({
    queryKey: ["accounts", "status"], queryFn: accountsStatus, enabled: section === "accounts",
    retry: false, ...accountsAuto,
  });
  const accountObs = useQuery({
    queryKey: ["accounts", "observations"], queryFn: accountsObservations, enabled: section === "accounts",
    retry: false, ...accountsAuto,
  });
  const personal = usePersonalAccounts(section === "accounts");
  async function checkLocalService(id: string) {
    setServiceCheck({ id, pending: true });
    const result = await personal.refetch();
    setServiceCheck({ id, pending: false, failed: result.isError,
      at: new Date().toLocaleTimeString(language === "zh" ? "zh-CN" : "en-US") });
  }
  const personalByAccount = new Map((personal.data?.accounts ?? []).map((row) => [row.account_id, row]));
  const [selectedAccount, chooseAccount] = usePersonalAccountSelection(section === "accounts" ? accountStatus.data?.accounts : undefined);
  const resourcesAuto = useAutoQuery(section === "compute");
  const resources = useQuery({ queryKey: ["settings", "resources"], queryFn: () => call<Resources>("settings_resources"), enabled: section === "compute", ...resourcesAuto });
  const storageAuto = useAutoQuery(section === "storage");
  const storage = useQuery({ queryKey: ["settings", "storage"], queryFn: () => call<Storage>("settings_storage"), enabled: section === "storage", retry: false, ...storageAuto });

  // Entering a section refreshes what that section shows.
  useEffect(() => {
    refreshVisible();
  }, [section, refreshVisible]);

  useEffect(() => {
    if (snapshot.data) setProxyDraft(snapshot.data.proxy.value);
  }, [snapshot.data]);

  useEffect(() => { setRecoveryNotice(""); }, [selectedAccount, section]);

  const setup = useMutation({
    mutationFn: (values: { venue: string; product: string; account?: string }) =>
      accountSetupStart(values.venue, values.product, values.account),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["accounts"] });
      queryClient.invalidateQueries({ queryKey: ["personal-accounts"] });
      if (!adding) setNotice(t(language, "setupOpened"));
    },
  });
  const refresh = useMutation({
    mutationFn: (account: string) => accountsRefresh(account),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["accounts"] });
      queryClient.invalidateQueries({ queryKey: ["personal-accounts"] });
    },
  });
  const request = refresh.data?.account === selectedAccount ? refresh.data?.local : undefined;
  const latestLocal = selectedAccount && !personal.isError ? personalByAccount.get(selectedAccount) : undefined;
  const read = latestLocal?.local_read;
  const bound = request?.state === "queued" && latestLocal?.credential_revision === request.revision
    && latestLocal.service_control?.writer_instance_id === request.writer
    && latestLocal.service_control.restore_epoch === request.epoch;
  const awaitingRead = bound && !!read && read.finished < request.ticket;
  const currentRead = useBalanceCurrent(read?.expires_at_ms);
  const matchedRead = bound && read?.trusted && Number.isSafeInteger(read.finished) &&
    read.finished === read.matched && read.matched >= request.ticket;
  const [overdue, setOverdue] = useState(false);
  useEffect(() => {
    setOverdue(false);
    if (!awaitingRead || section !== "accounts") return;
    const poll = window.setInterval(() => {
      if (!queryClient.isFetching({queryKey: ["personal-accounts"]})) {
        void queryClient.invalidateQueries({queryKey: ["personal-accounts"]});
      }
    }, 1800);
    const stop = window.setTimeout(() => { window.clearInterval(poll); setOverdue(true); }, 45000);
    return () => { window.clearInterval(poll); window.clearTimeout(stop); };
  }, [awaitingRead, request, queryClient, section]);
  const authorization = useMutation({
    mutationFn: (live: PersonalAccountStatus) => operatorContract({
      operation: "ACCOUNT_TRADING",
      id: live.account_id,
      revision: String(live.credential_revision),
      enabled: live.trading_authorized ? "false" : "true",
    }),
    onSettled: async () => {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["personal-accounts"] }),
        queryClient.invalidateQueries({ queryKey: ["accounts"] }),
      ]);
    },
  });
  const resume = useMutation({
    mutationFn: (account: string) => operatorContract({ id: account, operation: "RESUME_ACCOUNT" }),
    onSuccess: () => {
      setRecoveryNotice(language === "zh" ? "已确认原账户服务状态。" : "Original account service state confirmed.");
    },
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["personal-accounts"] });
      queryClient.invalidateQueries({ queryKey: ["accounts"] });
    },
    onError: (error) => setRecoveryNotice(databaseNotice((error as { code?: string })?.code, language) ?? (language === "zh" ? "恢复结果未确认，请重新查询本机交易服务状态。" : "Recovery result unconfirmed. Check local trading service status again.")),
  });
  const saveProxy = useMutation({
    mutationFn: (value: string) => call("settings_proxy_set", { value }),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["settings", "snapshot"] });
      setNotice(t(language, "savedRestart"));
    },
    onError: (error) => setNotice(String(error)),
  });

  const rows = (data: [string, React.ReactNode][]) => (
    <dl className="rows">
      {data.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );

  const openExternal = async (url: string) => {
    try {
      await invoke("plugin:opener|open_url", { url, with: null });
    } catch (error) {
      setNotice(`${t(language, "openLinkFailed")}: ${errorText(error)}`);
    }
  };
  const copyEmail = async () => {
    try {
      await invoke("plugin:clipboard-manager|write_text", { label: null, text: "linjim1900@gmail.com" });
      setEmailCopied(true);
      window.setTimeout(() => setEmailCopied(false), 1500);
    } catch (error) {
      setNotice(`${t(language, "copyEmailFailed")}: ${errorText(error)}`);
    }
  };

  return (
    <section className="page settings">
      <div className="page-head">
        <h1>{t(language, "settings")}</h1>
        <button className="ghost" onClick={refreshVisible}>
          {t(language, "refresh")}
        </button>
      </div>
      {notice ? <p className="ok-text small" role="status">{notice}</p> : null}
      <div className="settings-shell">
        <nav className="settings-nav" aria-label={t(language, "settings")}>
          {SECTIONS.map(([id, label, icon]) => (
            <button key={id} aria-current={section === id ? "page" : undefined}
                    className={section === id ? "settings-tab on" : "settings-tab"}
                    onClick={() => { setSection(id); setNotice(null); }}>
              <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none"
                   stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round">
                <path d={icon} />
              </svg>
              {t(language, label)}
            </button>
          ))}
        </nav>
        <div className="settings-body">
          {section === "general" ? (
            <article className="settings-general">
              <h2>{t(language, "general")}</h2>
              {rows([
                [t(language, "languageRow"), <>{language === "zh" ? "中文" : "English"}
                  <small className="muted">{t(language, "languageHint")}</small></>],
                [t(language, "theme"), (
                  <div className="segmented" role="radiogroup" aria-label={t(language, "theme")}>
                    {([["dark", t(language, "themeDark")], ["light", t(language, "themeLight")], ["system", t(language, "themeSystem")]] as const).map(([value, label]) => (
                      <button key={value} role="radio" aria-checked={theme === value} className={theme === value ? "on" : ""}
                              onClick={() => onTheme(value)}>
                        <span className="theme-preview" data-theme-preview={value} aria-hidden />{label}
                      </button>
                    ))}
                  </div>
                )],
                [t(language, "refreshInterval"), (
                  <div className="segmented" role="radiogroup" aria-label={t(language, "refreshInterval")}>
                    {REFRESH_OPTIONS.map((value) => (
                      <button key={value} role="radio" aria-checked={refreshSettings.intervalMs === value}
                              className={refreshSettings.intervalMs === value ? "on" : ""}
                              onClick={() => refreshSettings.setIntervalMs(value)}>
                        {value === 0 ? t(language, "refreshOff") : `${value / 1000}s`}
                      </button>
                    ))}
                  </div>
                )],
                [t(language, "layout"), (
                  <button className="ghost" onClick={() => {
                    ["myrmeon:trade-layout:v1", "myrmeon:trade-view:v1"].forEach((prefix) => {
                      Object.keys(localStorage).filter((key) => key.startsWith(prefix)).forEach((key) => localStorage.removeItem(key));
                    });
                    setNotice(t(language, "layoutReset"));
                  }}>{t(language, "resetLayout")}</button>
                )],
              ])}
              <div className="local-instruments">
                <button type="button" onClick={() => { window.location.hash = "#/capture/local"; }}>
                  {t(language, "localMarkets")} · {t(language, "capture")}<MarketIcon name="arrow" />
                </button>
              </div>
            </article>
          ) : null}

          {section === "access" ? <AiPermissionsPanel language={language} /> : null}

          {section === "accounts" ? (
            <article className="account-settings">
              {adding ? null : (
                <div className="page-head">
                  <div>
                    <h2>{t(language, "accounts")}</h2>
                    <p className="muted small">{t(language, "accountsSubtitle")}</p>
                  </div>
                  <button className="primary" onClick={() => setAdding(true)}>+ {t(language, "addAccount")}</button>
                </div>
              )}
              {adding ? (
                <section className="add-account">
                  <button className="back-link" onClick={() => setAdding(false)}>← {t(language, "backToAccounts")}</button>
                  <h2>{t(language, "addAccountTitle")}</h2>
                  <p className="muted">{t(language, "addAccountHint")}</p>
                  <div className="field-block">
                    <span className="field-label">{t(language, "exchange")}</span>
                    <div className="option-cards" role="radiogroup" aria-label={t(language, "exchange")}>
                      {["binance", "polymarket"].map((value) => (
                        <label key={value} className={addForm.venue === value ? "option-card on" : "option-card"}>
                          <input type="radio" name="venue" checked={addForm.venue === value}
                                 onChange={() => setAddForm({ venue: value, product: value === "binance" ? "SPOT" : "PREDICTION", account: addForm.account })} />
                          <span className="option-name">{value === "binance" ? "Binance" : "Polymarket"}</span>
                          <span className="option-radio" aria-hidden />
                        </label>
                      ))}
                    </div>
                  </div>
                  {addForm.venue === "binance" ? (
                    <div className="field-block">
                      <span className="field-label">{t(language, "marketType")}</span>
                      <div className="option-rows" role="radiogroup" aria-label={t(language, "marketType")}>
                        {["SPOT", "PERP"].map(value => (
                          <label key={value} className={addForm.product === value ? "option-row on" : "option-row"}>
                            <input type="radio" name="product" checked={addForm.product === value}
                                   onChange={() => setAddForm({ ...addForm, product: value })} />
                            <span className="option-radio" aria-hidden />
                            <span>{marketLabel(value, language)}</span>
                          </label>
                        ))}
                      </div>
                    </div>
                  ) : (
                    <>
                      <div className="field-block">
                        <span className="field-label">{t(language, "productType")}</span>
                        <div className="read-only-row">{marketLabel("PREDICTION", language)}</div>
                      </div>
                      <div className="field-block">
                        <span className="field-label">{t(language, "walletType")}</span>
                        <div className="wallet-row">
                          <div>
                            <strong>{t(language, "walletAuto")}</strong>
                            <p className="muted small">{t(language, "walletAutoHint")}</p>
                          </div>
                          <button className="ghost" onClick={() => setup.mutate({ venue: "polymarket", product: "PREDICTION", account: addForm.account || undefined })}>
                            {t(language, "autoDetect")}
                          </button>
                        </div>
                        <details className="wallet-details">
                          <summary>{t(language, "walletSupported")}</summary>
                          <div className="wallet-grid">
                            {SUPPORTED_WALLETS.map(([zh, en, code]) => (
                              <div key={en} className="wallet-cell">
                                <strong>{language === "zh" ? zh : en}</strong>
                                <span className="mono muted small">{code}</span>
                              </div>
                            ))}
                          </div>
                        </details>
                      </div>
                    </>
                  )}
                  <div className="field-block">
                    <label className="field-label" htmlFor="settings-account-name">{t(language, "accountName")}</label>
                    <input id="settings-account-name" className="text-field" value={addForm.account} placeholder={t(language, "accountNamePlaceholder")}
                           onChange={(event) => setAddForm({ ...addForm, account: event.target.value })} />
                  </div>
                  <div className="secure-note">
                    <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
                      <rect x="4" y="10" width="16" height="11" rx="2" /><path d="M7 10V8a5 5 0 1 1 10 0v2m-5 4v3" />
                    </svg>
                    <div>
                      <strong>{t(language, "secureEntry")}</strong>
                      <p>{t(language, addForm.venue === "polymarket" ? "secureEntryHintPoly" : "secureEntryHint")}</p>
                    </div>
                  </div>
                  <button className="wide" disabled={setup.isPending}
                          onClick={() => setup.mutate({ venue: addForm.venue, product: addForm.product, account: addForm.account || undefined })}>
                    {setup.isPending ? t(language, "loading") : `${t(language, "next")} →`}
                  </button>
                  {setup.error ? <p className="error">{accountIssue(setup.error, language)[1]}</p> : null}
                  {setup.data ? <p className="ok-text small">{t(language, "setupOpened")}</p> : null}
                  <p className="muted small add-footer">{t(language, "addFooter")}</p>
                </section>
              ) : (
                <>
                  {accountStatus.isPending ? <p className="muted">{t(language, "loading")}</p> : null}
                  {accountStatus.error ? <p className="error">{accountIssue(accountStatus.error, language)[1]}</p> : null}
                  {(personal.isError || accountObs.isError) && <p role="alert" className="error">{language === "zh" ? "无法加载最新账户状态，请检查本机服务并重试。" : "Unable to load current account status. Check the local service and try again."}</p>}
                  {accountStatus.data && accountStatus.data.accounts.length === 0 && !adding ? (
                    <p className="muted">{t(language, "noAccounts")}</p>
                  ) : null}
                  {accountStatus.data?.accounts.length ? (
                    <div className="table-wrap account-list">
                      <table>
                        <thead>
                          <tr>
                            <th scope="col">{t(language, "accountColumn")}</th>
                            <th scope="col">{t(language, "connectionColumn")}</th>
                            <th scope="col">{language === "zh" ? "本机交易服务" : "Local service"}</th>
                            <th scope="col">{language === "zh" ? "本机交易授权" : "Local authorization"}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {(accountStatus.data.accounts ?? []).map((account: AccountStatus) => {
                            const observation = accountObs.data?.accounts[account.account_id];
                            const service = personal.isError ? undefined : personalByAccount.get(account.account_id);
                            const local = localService(service, language, personal.isPending);
                            const issue = observation && observationIssue(account, observation, language);
                            const state = accountObs.isError ? ["bad", t(language, "readFailed")]
                              : accountObs.isPending ? ["muted", t(language, "loading")]
                              : !observation ? ["muted", t(language, "neverRead")]
                              : issue ? ["bad", issue[0]]
                              : balanceCurrent(account, observation) && (account.product === "SPOT" || observation.positions?.complete === true)
                                ? ["ok", t(language, "connected")]
                                : ["muted", language==="zh"?"读数不完整":"Incomplete reading"];
                            return (
                              <tr key={account.account_id} className={selectedAccount === account.account_id ? "selected" : ""}
                                  onClick={() => chooseAccount(account.account_id)}>
                                <td>
                                  <button className="account-name" aria-pressed={selectedAccount === account.account_id}
                                    onClick={(event) => { event.stopPropagation(); chooseAccount(account.account_id); }}>{account.account_id}</button>
                                  <span className="account-market">{accountMarketName(account, language)}</span>
                                </td>
                                <td data-label={t(language, "connectionColumn")}>
                                  <span className="account-state"><span aria-hidden className={`dot ${state[0]}`} />{state[1]}</span>
                                </td>
                                <td data-label={language === "zh" ? "本机交易服务" : "Local service"}>
                                  <span className="account-state"><span aria-hidden className={`dot ${local.tone}`} />{local.label}</span>
                                </td>
                                <td data-label={language === "zh" ? "本机交易授权" : "Local authorization"}>{grantLabel(service, language)}</td>
                              </tr>
                            );
                          })}
                        </tbody>
                      </table>
                    </div>
                  ) : null}
                  {(() => {
                    const account = (accountStatus.data?.accounts ?? []).find((row) => row.account_id === selectedAccount);
                    if (!account) return null;
                    const latest = accountObs.data?.accounts[account.account_id];
                    const observation = !accountObs.isError && observationMatches(account, latest) ? latest : undefined;
                    const verifiedAt = latest?.credential_revision === account.revision
                      ? latest?.last_matched_at_ns ?? account.last_verified_at_ns : account.last_verified_at_ns;
                    const futures = account.product === "PERP";
                    const incomplete = observation?.positions?.complete !== true;
                    const summary = observation && balanceCurrent(account, observation) ? observation.summary : null;
                    const owner = personalByAccount.get(account.account_id);
                    const live = personal.isError ? undefined : owner;
                    const local = localService(live, language, personal.isPending);
                    const failure = refresh.variables === account.account_id && !refresh.isPending
                      ? refresh.error ?? (refresh.data?.ok === false ? refresh.data.error || "unknown" : null) : null;
                    const issue = failure ? accountIssue(failure, language)
                      : latest && observationIssue(account, latest, language);
                    const checked = serviceCheck?.id === account.account_id ? serviceCheck : undefined;
                    return (
                      <section className="account-detail">
                        <div className="page-head">
                          <div>
                            <h3>{account.account_id}</h3>
                            <p className="muted small">{accountMarketName(account, language)}</p>
                          </div>
                          <div className="toolbar">
                            <button className="ghost" disabled={refresh.isPending || (awaitingRead && !overdue)}
                                    onClick={() => refresh.mutate(account.account_id)}>
                              {refresh.isPending && refresh.variables === account.account_id
                                ? (language === "zh" ? "正在核实连接…" : "Checking connection…") : t(language, "refreshShort")}
                            </button>
                            <button className="ghost" onClick={() => setup.mutate({
                              venue: account.venue === "polymarket" ? "polymarket" : "binance",
                              product: account.product === "PREDICTION_CLAIM" ? "PREDICTION" : (account.product ?? "SPOT"),
                              account: account.account_id,
                            })}>
                              {t(language, "updateCredential")}
                            </button>
                          </div>
                        </div>
                        {owner && owner.credential_revision === account.revision && owner.venue === account.venue
                          && owner.product === account.product && owner.environment === account.environment &&
                          <AccountStop language={language} account={owner} unavailable={personal.isError} />}
                        <div className="settings-service" role="status">
                          <div>
                            <div className="settings-service-heading">
                              <strong><span className={`dot ${local.tone}`} aria-hidden /> {language === "zh" ? "本机交易服务" : "Local service"} · {local.label}</strong>
                              {live?.last_sync_at_ns && <span className="muted small">{language === "zh" ? "最近同步 " : "Last sync "}{utcText(live.last_sync_at_ns)}</span>}
                            </div>
                            <div className="settings-authorization">
                              <span>{language === "zh" ? "本机交易授权" : "Local authorization"} · {grantLabel(live, language)}</span>
                              {typeof live?.trading_authorized === "boolean" && <>
                                <button className={live.trading_authorized ? "danger" : "primary"}
                                  disabled={authorization.isPending} onClick={() => authorization.mutate(live)}>
                                  {live.trading_authorized
                                    ? (language === "zh" ? "撤销授权" : "Revoke authorization")
                                    : (language === "zh" ? "授权交易" : "Authorize trading")}
                                </button>
                                <span className="secondary small">{language === "zh" ? "仅更改本机授权，不会下单或更改交易所权限。"
                                  : "Only local authorization changes. No orders are placed or exchange permissions changed."}</span>
                              </>}
                            </div>
                            {authorization.isError && authorization.variables.account_id === account.account_id &&
                              <p role="alert" className="error">{language === "zh" ? "未能确认授权变更，请核对账户状态后重试。"
                                : "Couldn’t confirm the change. Check the account status and try again."}</p>}
                            {request && <p className="small" role="status">{language === "zh"
                              ? live?.service_status === "offline" ? "服务未运行。请先恢复本机交易服务，再刷新账户。"
                                : !bound || !read ? "未收到当前服务的核验回执。请重新加载本机交易服务状态。"
                                : awaitingRead ? overdue ? "服务仍未完成核验。请检查连接后再刷新。" : "本机服务已收到请求，正在核对余额…"
                                : matchedRead && !currentRead ? "上次余额核验已过期，请刷新账号连接状态。"
                                : matchedRead && (futures || read.cash) ? "本机交易服务已完成本次余额核验。"
                                : "本次余额核验未通过。请检查下方同步状态。"
                              : live?.service_status === "offline" ? "Service offline. Resume it before refreshing."
                                : !bound || !read ? "No confirmation from the current service. Reload its status."
                                : awaitingRead ? overdue ? "No result yet. Check the connection and refresh." : "Local balance check queued…"
                                : matchedRead && !currentRead ? "Balance check expired. Refresh the account connection."
                                : matchedRead && (futures || read.cash) ? "Local balance verified."
                                : "Balance not verified. Check the sync details below."}</p>}
                            {!!live?.resumed_strategies?.length &&
                              <p className="small">{language === "zh" ? "已按原授权独立恢复的策略" : "Resumed under existing authority"} · {live.resumed_strategies.join(", ")}</p>}
                            {!futures && <div className="settings-available">
                              <ServiceBalance language={language} details account={
                                live && live.credential_revision === account.revision && live.venue === account.venue &&
                                live.product === account.product && live.environment === account.environment &&
                                (!request || (bound && read && read.matched >= request.ticket)) && !failure && !refresh.isPending &&
                                observation && balanceCurrent(account, observation) ? live : undefined} />
                            </div>}
                            {live?.database_issue && <p role="alert">{databaseNotice(live.database_issue, language)}</p>}
                            {live?.service_status === "needs_repair" && live.detail !== "REINITIALIZE_REQUIRED" && (
                              <p className="muted small">{language === "zh"
                                ? "检测到历史绑定，但不能唯一核对当前账户；未重建账户、未重置余额，请联系维护者核对原记录。"
                                : "An earlier binding exists, but the current account cannot be uniquely verified. No account was rebuilt and balances were not reset."}</p>
                            )}
                            {live && <RecoveryLink key={live.account_id} status={live} language={language} open={() => {
                              chooseAccount(live.account_id);
                              window.location.hash = "#/orders/pending";
                            }}/>}
                            <AccountRecovery account={live} language={language}
                              before={bound && read && !awaitingRead ? request.review_before : undefined} />
                            {live?.service_status === "emergency_stopped" && (
                              <p role="alert" className="muted small">{language === "zh"
                                ? "用户紧急停止仍然生效。普通恢复不会解除该停止。"
                                : "Your emergency stop remains active. Ordinary recovery does not clear it."}</p>
                            )}
                            {live?.service_status === "offline" && live.detail && (
                              <p className="muted small">{language === "zh" ? "上次启动失败。 " : "Last startup failed. "}
                                {accountIssue(live.detail, language)[1]}</p>
                            )}
                            {(live?.service_status === "control_unavailable" || personal.isError) &&
                              <p className="muted small">{serviceQueryNotice(live?.detail ?? null, language)}</p>}
                            <div className="service-actions">
                            {(personal.isError || (live && showServiceCheck(live))) && (
                              <button className="ghost" disabled={personal.isFetching || resume.isPending} aria-busy={!!checked?.pending}
                                onClick={() => void checkLocalService(account.account_id)}>
                                {checked?.pending ? (language === "zh" ? "正在查询…" : "Checking…")
                                  : (language === "zh" ? "重新查询本机交易服务状态" : "Check local trading service status")}
                              </button>
                            )}
                            {live?.allowed_actions.includes("resume") && (
                              <button className="ghost service-resume" disabled={resume.isPending || !!checked?.pending}
                                      aria-busy={resume.isPending}
                                      onClick={() => { setRecoveryNotice(""); resume.mutate(live.account_id); }}>
                                {resume.isPending
                                  ? (language === "zh" ? "正在恢复…" : "Connecting…")
                                  : (language === "zh" ? "恢复本机服务" : "Resume local service")}
                              </button>
                            )}
                            {checked?.at && <span className="muted small">{checked.at} {checked.failed
                              ? (language === "zh" ? "查询失败" : "Check failed")
                              : (language === "zh" ? "已查询" : "Checked")}</span>}
                            </div>
                            {recoveryNotice && resume.variables === account.account_id && live?.service_status !== "needs_review"
                              && (!resume.isError || (live?.allowed_actions.includes("resume") && !live.database_issue))
                              && <p role={resume.isError ? "alert" : "status"} className={resume.isError ? "error" : "ok-text"}>{recoveryNotice}</p>}
                          </div>
                        </div>
                        {setup.variables?.account === account.account_id && setup.error && <p role="alert" className="error">{accountIssue(setup.error, language)[1]}</p>}
                        {issue && <p role="alert" className="warn-block">
                          {issue[1]} {latest && !observation ? (language === "zh" ? "资产数据已隐藏。" : "Balances and positions are hidden.")
                            : summary ? t(language, "retainedWarning") : ""}
                        </p>}
                        <h3>{language === "zh" ? "交易所资产" : "Exchange balances"}</h3>
                        {summary ? (
                          <dl className="exchange-balances">
                            {!incomplete && summary.portfolio != null ? (
                              <div>
                                <dt>{t(language, "portfolioMetric")}</dt>
                                <dd>{summary.portfolio} <span>{summary.asset}</span></dd>
                              </div>
                            ) : null}
                            <div>
                              <dt>{futures ? (language==="zh"?"钱包余额":"Wallet balance") : t(language, "cashMetric")}</dt>
                              <dd>{summary.cash} <span>{summary.asset}</span></dd>
                            </div>
                          </dl>
                        ) : (
                          !issue && !accountObs.isError && !accountObs.isPending && <p className="muted small">{latest ? (language==="zh"?"余额缺失或已过期，请刷新账户。":"Balances are missing or out of date. Refresh the account.") : t(language, "neverReadHint")}</p>
                        )}
                        {observation?.collateral ? (
                          <>
                            <div className="section-head">
                              <h4>{incomplete ? (language==="zh"?"已读取的持仓记录":"Available position records") : t(language, "currentPositions")}</h4>
                              <span className="muted small">{`${observation.positions?.open ?? "—"} ${t(language, "markets")}`}</span>
                            </div>
                            {incomplete && <p className="warn-block" role="status">
                              {language==="zh"?"持仓缺页或读数已过期，无法计算总资产。":"Positions incomplete or stale. Portfolio total unavailable."}
                              {observation.positions?.status === "PARTIAL" && observation.positions.observed_at_ns
                                ? (language==="zh" ? " · 部分读取 " : " · Partial read ") + utcText(observation.positions.observed_at_ns) : ""}
                              {language==="zh" ? " · 上次完整读取 " : " · Last complete read "}
                              {utcText(observation.positions?.last_complete_at_ns)}
                            </p>}
                            {observation.positions && observation.positions.rows.length ? (
                              <div className="table-wrap account-positions">
                                <table>
                                  <thead>
                                    <tr>
                                      <th scope="col">{t(language, "marketColumn")}</th>
                                      <th scope="col">{t(language, "direction")}</th>
                                      <th scope="col">{t(language, "size")}</th>
                                      <th scope="col">{t(language, "value")}</th>
                                      <th scope="col">{t(language, "pnl")}</th>
                                    </tr>
                                  </thead>
                                  <tbody>
                                    {observation.positions.rows.filter((row) => !row.archived).map((row, index) => {
                                      const pnl = row.unrealized_pnl ?? row.total_pnl ?? null;
                                      const positive = pnl !== null && !String(pnl).startsWith("-");
                                      return (
                                        <tr key={`${row.event_slug ?? "p"}-${index}`}>
                                          <td>{row.title ?? row.event_slug ?? "—"}</td>
                                          <td className={row.outcome === "No" ? "outcome-no" : "outcome-yes"}>{row.outcome ?? "—"}</td>
                                          <td className="mono">{row.size ?? "—"}</td>
                                          <td className="mono">{row.current_value ?? "—"}</td>
                                          <td className={pnl === null ? "mono" : positive ? "pnl-up" : "pnl-down"}>
                                            {pnl === null ? "—" : `${positive ? "+" : ""}${pnl}`}
                                          </td>
                                        </tr>
                                      );
                                    })}
                                  </tbody>
                                </table>
                              </div>
                            ) : incomplete ? null : <p className="muted small">{t(language, "noPositions")}</p>}
                          </>
                        ) : observation && observation.balances.assets.length ? (
                          <>
                            <div className="section-head">
                              <h4>{observation.balances.current ? t(language, "currentHoldings") :
                                (language==="zh"?"历史余额":"Previous balances")}</h4>
                              {observation.balances.observed_at_ns && <small>{utcText(observation.balances.observed_at_ns)}</small>}
                            </div>
                            <div className="table-wrap account-assets">
                              <table>
                                <thead><tr><th scope="col">{language==="zh"?"资产":"Asset"}</th>
                                  <th scope="col">{futures ? (language==="zh"?"钱包余额":"Wallet balance") : t(language, "free")}</th>
                                  <th scope="col">{futures ? (language==="zh"?"可用余额":"Available balance") : t(language, "settingsLocked")}</th></tr></thead>
                                <tbody>
                                  {observation.balances.assets.map((row) => (
                                    <tr key={row.asset}><td>{row.asset}</td><td className="mono">{(futures ? row.wallet : row.free) ?? "—"}</td><td className="mono">{(futures ? row.available : row.locked) ?? "—"}</td></tr>
                                  ))}
                                </tbody>
                              </table>
                            </div>
                          </>
                        ) : null}
                        {futures && observation && incomplete && <p role="status" className="warn-block">
                          {language==="zh"?"合约持仓缺失或已过期，请重新读取。":"Futures positions missing or stale. Refresh the account."}
                        </p>}
                        {futures && observation?.positions && <div className="table-wrap account-positions">
                          <h4>{observation.positions.complete ? t(language, "currentPositions")
                            : (language==="zh"?"持仓记录不完整":"Incomplete position records")}</h4>
                          {observation.positions.observed_at_ns && <small>{utcText(observation.positions.observed_at_ns)}</small>}
                          {observation.positions.rows.length > 0 ? <table>
                            <thead><tr>{(language==="zh"?["合约","持仓方向","持仓量","入场价","标记价","未实现盈亏"]:
                              ["Contract","Side","Size","Entry price","Mark price","Unrealized P&L"])
                              .map(name=><th key={name} scope="col">{name}</th>)}</tr></thead>
                            <tbody>{observation.positions.rows.map((row,index)=><tr key={index}>
                              <td>{row.symbol ?? "—"}</td><td>{row.side ?? "—"}</td><td>{row.size ?? "—"}</td>
                              <td>{row.entry_price ?? "—"}</td><td>{row.mark_price ?? "—"}</td><td>{row.unrealized_pnl ?? "—"}</td>
                            </tr>)}</tbody>
                          </table> : observation.positions.complete ? <p>{t(language, "noPositions")}</p> : null}
                        </div>}
                        <details className="account-details">
                          <summary>{t(language, "accountDetails")}</summary>
                          {rows([
                            [t(language, "credentialState"), account.state === "CONFIGURED" ? t(language, "configuredShort") : (language === "zh" ? "未就绪" : "Not ready")],
                            [language === "zh" ? "上次读取尝试" : "Last read attempt", latest?.last_attempt_at_ns ? utcText(latest.last_attempt_at_ns) : t(language, "neverRead")],
                            [language==="zh"?"上次核实身份":"Last identity match", verifiedAt ? utcText(verifiedAt) : t(language, "neverRead")],
                            [t(language, "lockedByOrders"), summary?.locked != null ? `${summary.locked} ${summary.asset}` : "—"],
                            [futures ? (language==="zh"?"可用余额":"Available balance") : t(language, "availableToTrade"), summary?.available != null ? `${summary.available} ${summary.asset}` : "—"],
                          ])}
                          <p className="muted small">{futures ? (language==="zh"?"钱包余额与可用余额均来自交易所，两者差额可能包含仓位保证金及未实现盈亏。":"Wallet and available balances come from the venue. Their difference may include margin and unrealized P&L.") : t(language, account.venue === "polymarket" ? "summaryNotePoly" : "summaryNoteSpot")}</p>
                        </details>
                      </section>
                    );
                  })()}
                </>
              )}
              {adding ? null : <p className="muted small">{t(language, "accountsHint")}</p>}
            </article>
          ) : null}

          {section === "network" ? (
            <article className="settings-network">
              <h2>{t(language, "network")}</h2>
              {snapshot.data ? rows([
                [t(language, "currentRoute"), <>
                  <span className="mono">{snapshot.data.proxy.value}</span>
                  <small className="muted">{snapshot.data.proxy.source === "desktop" ? t(language, "savedHere") : t(language, "fromProcess")}</small>
                </>],
              ]) : null}
              <label htmlFor="settings-proxy">{t(language, "proxyField")}</label>
              <div className="toolbar">
                <input id="settings-proxy" value={proxyDraft} onChange={(event) => setProxyDraft(event.target.value)}
                       aria-describedby="settings-proxy-hint" className="wide-input" />
                <button className="primary" onClick={() => saveProxy.mutate(proxyDraft)} disabled={saveProxy.isPending}>{t(language, "save")}</button>
              </div>
              <p id="settings-proxy-hint" className="secondary small">{t(language, "proxyHint")}</p>
              <PublicProbe key={snapshot.data?.proxy.value} language={language} />
            </article>
          ) : null}

          {section === "storage" ? (
            <article className="settings-storage">
              <h2>{t(language, "storage")}</h2>
              {snapshot.data ? rows([
                [t(language, "dataRoot"), snapshot.data.data_root ? <span className="mono">{snapshot.data.data_root}</span> : t(language, "installEnvMissing")],
                [t(language, "configRoot"), snapshot.data.config_root ? <span className="mono">{snapshot.data.config_root}</span> : t(language, "installEnvMissing")],
                [t(language, "captureRootLabel"), snapshot.data.capture_roots.length
                  ? <ul className="path-list">{snapshot.data.capture_roots.map((root) => <li key={root} className="mono">{root}</li>)}</ul>
                  : t(language, "rootNotConfigured")],
              ]) : null}
              {storage.isPending ? <p className="muted">{t(language, "loading")}</p> : null}
              {storage.data && storage.data.error === "INSTALL_CONFIG_MISSING" ? (
                <p className="warn-block">{t(language, "installConfigMissingHint")}</p>
              ) : null}
              {storage.data && storage.data.error !== "INSTALL_CONFIG_MISSING" ? (
                <details className="account-details">
                  <summary>{language === "zh" ? "存储配置与清理权限" : "Storage configuration and retention access"}</summary>
                  {rows([
                    [t(language, "storageConfigPath"), storage.data.config_path
                      ? <span className="mono">{storage.data.config_path}</span> : t(language, "installEnvMissing")],
                    [t(language, "storageConfigState"), storage.data.config_present ? t(language, "present") : t(language, "missing")],
                    [t(language, "storageRoots"), (() => {
                      const roots = Object.entries(storage.data?.config?.roots ?? {});
                      return roots.length
                        ? <ul className="path-list">{roots.map(([kind, root]) => <li key={kind}><code>{kind}</code> <span className="mono">{root}</span></li>)}</ul>
                        : t(language, "rootsEmptyAuto");
                    })()],
                    [t(language, "retentionAdmins"), (() => {
                      const admins = storage.data?.config?.retention_principals ?? [];
                      return admins.length ? admins.join(" · ") : t(language, "none");
                    })()],
                  ])}
                </details>
              ) : null}
              {storage.data?.categories && storage.data.categories.length ? (
                <div className="table-wrap">
                  <table>
                    <thead>
                      <tr>
                        <th scope="col">{t(language, "storageKind")}</th>
                        <th scope="col">{t(language, "storageUsed")}</th>
                        <th scope="col">{t(language, "storageVolumeFree")}</th>
                        <th scope="col">{t(language, "storageRetention")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {storage.data.categories.map((row) => (
                        <tr key={row.kind}>
                          <td><code>{row.kind}</code></td>
                          <td className="mono">{row.measured && row.bytes !== null && row.bytes !== undefined
                            ? `${bytes(Number(row.bytes))} · ${row.files ?? 0} ${t(language, "files")}`
                            : t(language, "notMeasured")}</td>
                          <td className="mono">{row.free_bytes !== null && row.free_bytes !== undefined ? bytes(Number(row.free_bytes)) : "—"}</td>
                          <td>{row.retention_days ? `${row.retention_days} d` : t(language, "retentionOff")}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : null}
              {storage.data && !storage.data.available && storage.data.error !== "INSTALL_CONFIG_MISSING" ? (
                <p className="warn-text">{`${t(language, "storageUnavailable")} · ${storage.data.error ?? ""} ${storage.data.detail ?? ""}`}</p>
              ) : null}
              {storage.data?.usage ? (
                <details className="account-details">
                  <summary>{t(language, "rawInventory")}</summary>
                  <pre className="diag small">{JSON.stringify(storage.data.usage, null, 2)}</pre>
                </details>
              ) : null}
              <p className="muted small">{t(language, "storageHint")}</p>
            </article>
          ) : null}

          {section === "compute" ? (
            <article>
              <h2>{t(language, "compute")}</h2>
              {resources.isPending ? <p className="muted">{t(language, "loading")}</p> : null}
              {resources.data ? rows([
                [t(language, "cpu"), `${resources.data.cpu ?? "—"} · ${resources.data.cores ?? "—"} ${t(language, "threads")}`],
                [t(language, "memory"), capacity(resources.data.memory_total, resources.data.memory_available, language)],
                [t(language, "disk"), capacity(resources.data.disk_total, resources.data.disk_free, language, resources.data.disk_path)],
                ...(resources.data.capture_disk_path && resources.data.capture_disk_path !== resources.data.disk_path
                  ? [[t(language, "captureDisk"), capacity(resources.data.capture_disk_total, resources.data.capture_disk_free,
                    language, resources.data.capture_disk_path)] as [string, React.ReactNode]]
                  : []),
              ]) : null}
              <h3>GPU</h3>
              {resources.data ? rows([
                [t(language, "gpuDetected"), resources.data.gpu.detected ? t(language, "settingsYes") : t(language, "settingsNo")],
                [t(language, "gpuSupported"), resources.data.gpu.supported ? t(language, "settingsYes") : t(language, "settingsNo")],
                [t(language, "gpuInUse"), resources.data.gpu.in_use ? t(language, "settingsYes") : t(language, "settingsNo")],
              ]) : null}
              <p className="muted small">{t(language, "gpuNoteCpuOnly")}</p>
            </article>
          ) : null}

          {section === "about" ? (
            <article className="about-card">
              <div className="about-brand">
                <img className="about-logo" src={antLogo} alt="Myrmeon" />
                <div>
                  <img className="about-wordmark wordmark-for-dark" src={wordmarkDark} alt="Myrmeon Quant" />
                  <img className="about-wordmark wordmark-for-light" src={wordmark} alt="" aria-hidden />
                  <p className={language === "zh" ? "about-tagline about-tagline-zh" : "about-tagline"}>
                    {t(language, "tagline")}
                  </p>
                </div>
              </div>
              <dl className="rows about-facts">
                <div>
                  <dt>{t(language, "product")}</dt>
                  <dd>Myrmeon Quant</dd>
                </div>
                <BuildFacts language={language} />
                <div>
                  <dt>{t(language, "developer")}</dt>
                  <dd>Linz</dd>
                </div>
                <div>
                  <dt>{t(language, "github")}</dt>
                  <dd>
                    <button className="link" onClick={() => { void openExternal(GITHUB_URL); }}>
                      {GITHUB_URL}
                    </button>
                  </dd>
                </div>
                <div>
                  <dt>{t(language, "contactEmail")}</dt>
                  <dd className="about-email">
                    <span className="mono">linjim1900@gmail.com</span>
                    <button className="ghost small" onClick={() => { void copyEmail(); }}>
                      {emailCopied ? t(language, "emailCopied") : t(language, "copyEmail")}
                    </button>
                    <button className="ghost small" onClick={() => { void openExternal("mailto:linjim1900@gmail.com"); }}>
                      {t(language, "openEmail")}
                    </button>
                  </dd>
                </div>
              </dl>
              <section className="about-support">
                <h3>{t(language, "supportTitle")}</h3>
                <div className="about-support-actions">
                  <button className="ghost" onClick={() => { void openExternal(GITHUB_URL); }}>
                    <span aria-hidden="true">☆</span> {t(language, "starOnGitHub")}
                  </button>
                  <button className="ghost" onClick={() => { void openExternal(RELEASES_URL); }}>
                    {t(language, "viewReleases")}
                  </button>
                </div>
                <p className="muted small">{t(language, "supportWatchHint")}</p>
              </section>
              <p className="muted small about-copyright">Copyright © 2026 Linz</p>
              <div className="about-licenses">
                <h3>{t(language, "thirdPartyLicenses")}</h3>
                <p className="muted small">{t(language, "licenseNote")}</p>
              </div>
            </article>
          ) : null}

          {snapshot.error ? <p className="error">{String(snapshot.error)}</p> : null}
        </div>
      </div>
    </section>
  );
}
