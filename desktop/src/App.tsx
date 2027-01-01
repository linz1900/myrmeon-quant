import { CapturePage } from "./pages/Capture";
import { StrategyCenterPage } from "./pages/StrategyCenter";
import { SettingsPage } from "./pages/Settings";
import { t, type Language } from "./i18n";
import antMark from "./assets/brand/ant-64.png";
import wordmark from "./assets/brand/myrmeon-quant-wordmark.svg";
import wordmarkDark from "./assets/brand/myrmeon-quant-wordmark-dark.svg";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import {
  isWorkbenchPage,
  routeForPage,
  routeFromHash,
  WORKBENCH_OPEN_EVENT,
  type TopPage,
  type WorkbenchOpenRequest,
  type WorkbenchRoute,
} from "./workbenchRoute";

const NAV: TopPage[] = ["capture", "strategies", "settings"];
const LANGUAGE_KEY = "myrmeon.v1.language";
const THEME_KEY = "myrmeon.v1.theme";

function themeValue(value: unknown) {
  return value === "dark" || value === "light" || value === "system" ? value : undefined;
}

function initialTheme() {
  try {
    return themeValue(localStorage.getItem(THEME_KEY));
  } catch {
    return undefined;
  }
}

function useDesktopTheme() {
  const [choice, setChoice] = useState(initialTheme);
  const preferences = useQuery({
    queryKey: ["settings", "prefs"],
    queryFn: () => invoke<{ preferences: { theme?: string } }>("settings_preferences"),
    enabled: choice === undefined,
    staleTime: Infinity,
  });
  const theme = choice ?? themeValue(preferences.data?.preferences?.theme) ?? "dark";
  const [systemLight, setSystemLight] = useState(() => window.matchMedia("(prefers-color-scheme: light)").matches);
  const light = theme === "system" ? systemLight : theme === "light";

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = light ? "light" : "dark";
  }, [light]);

  useEffect(() => {
    if (theme !== "system") return;
    const media = window.matchMedia("(prefers-color-scheme: light)");
    const sync = () => setSystemLight(media.matches);
    sync();
    media.addEventListener("change", sync);
    return () => media.removeEventListener("change", sync);
  }, [theme]);

  // Serialize quick switches so a slow earlier save cannot overwrite the latest selection.
  const save = useMutation({
    scope: { id: THEME_KEY },
    mutationFn: (value: string) => invoke("settings_update", { preferences: { theme: value } }),
  });
  const { reset, status } = save;
  useEffect(() => {
    if (status !== "success" && status !== "error") return;
    const id = window.setTimeout(reset, status === "success" ? 1800 : 6000);
    return () => window.clearTimeout(id);
  }, [reset, status]);

  function onTheme(value: string) {
    const next = themeValue(value);
    if (!next) return;
    setChoice(next);
    try {
      localStorage.setItem(THEME_KEY, next);
    } catch {
      // The selected theme still applies when WebView storage is unavailable.
    }
    save.mutate(next);
  }
  return { theme, light, onTheme, status };
}

function initialLanguage(): Language {
  try {
    return localStorage.getItem(LANGUAGE_KEY) === "en" ? "en" : "zh";
  } catch {
    return "zh";
  }
}

export default function App() {
  const [route, setRoute] = useState<WorkbenchRoute>(() => routeFromHash(window.location.hash));
  const [language, setLanguage] = useState<Language>(initialLanguage);
  const { theme, light, onTheme, status } = useDesktopTheme();
  const switchLabel = language === "zh"
    ? (light ? "切换到深色主题" : "切换到浅色主题")
    : (light ? "Switch to dark theme" : "Switch to light theme");
  const handledOpen = useRef(new Set<string>());

  useEffect(() => {
    const onHash = () => setRoute(routeFromHash(window.location.hash));
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  // MCP open_workbench requests arrive through the private Tauri event bridge. The
  // command peek keeps a request until the renderer acknowledges it, so an event
  // emitted just before this listener is registered is still picked up on mount.
  // Only a fixed page name moves from Rust to the renderer here, never a URL.
  useEffect(() => {
    let stopped = false;
    let unlisten: UnlistenFn | undefined;
    const applyOpenRequest = (request: WorkbenchOpenRequest | null | undefined) => {
      if (!request || typeof request.request_id !== "string" || !isWorkbenchPage(request.page)) return;
      if (handledOpen.current.has(request.request_id)) return;
      handledOpen.current.add(request.request_id);
      setRoute(routeForPage(request.page, request.request_id));
      void invoke("ack_workbench_open", { requestId: request.request_id }).catch(() => undefined);
    };
    const connect = async () => {
      let registered: UnlistenFn | undefined;
      try {
        registered = await listen<WorkbenchOpenRequest>(WORKBENCH_OPEN_EVENT, (event) => applyOpenRequest(event.payload));
        if (stopped) {
          registered();
          return;
        }
        unlisten = registered;
        const pending = await invoke<WorkbenchOpenRequest | null>("pending_workbench_open");
        if (!stopped) applyOpenRequest(pending);
      } catch {
        // A plain browser preview has no Tauri event bridge; hash navigation still works.
        registered?.();
      }
    };
    void connect();
    return () => {
      stopped = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    try {
      localStorage.setItem(LANGUAGE_KEY, language);
    } catch {
      // Private browsing may refuse persistence; the in-memory language still applies.
    }
    document.documentElement.lang = language === "zh" ? "zh" : "en";
  }, [language]);

  const go = (next: TopPage) => {
    window.location.hash = `#/${next}`;
    setRoute(routeForPage(next === "capture" ? "home" : next));
  };
  const viewKey = route.navigation ?? `${route.page}:${route.panel ?? ""}:${route.tab ?? ""}:${route.livePage ?? ""}`;

  return (
    <div className="shell">
      <header className="topbar">
        <div className="brand" role="img" aria-label="Myrmeon Quant">
          <img className="brand-ant" src={antMark} width={30} height={30} alt="" aria-hidden />
          <img className="brand-wordmark wordmark-for-dark" src={wordmarkDark} alt="" aria-hidden />
          <img className="brand-wordmark wordmark-for-light" src={wordmark} alt="" aria-hidden />
        </div>
        <nav aria-label="Myrmeon Quant">
          {NAV.map((name) => (
            <button
              key={name}
              className={route.page === name ? "nav on" : "nav"}
              aria-current={route.page === name ? "page" : undefined}
              onClick={() => go(name)}
            >
              {t(language, name)}
            </button>
          ))}
        </nav>
        <div className="shell-tools">
          <div className="lang" role="radiogroup" aria-label={t(language, "language")}>
            {(["zh", "en"] as const).map((value) => (
              <label key={value} lang={value}>
                <input type="radio" name="language" className="visually-hidden" checked={language === value}
                  onChange={() => setLanguage(value)} />
                <span>{value === "zh" ? "中文" : "English"}</span>
              </label>
            ))}
          </div>
          <button type="button" className="shell-theme" title={switchLabel} aria-label={switchLabel}
            onClick={() => onTheme(light ? "dark" : "light")}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor"
              strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
              {light ? <path d="M10 3a9.2 9.2 0 1 0 11 11A9.2 9.2 0 0 1 10 3Z" /> : (
                <>
                  <circle cx="12" cy="12" r="4" />
                  <path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2L19 19M5 19l1.4-1.4M17.6 6.4 19 5" />
                </>
              )}
            </svg>
          </button>
          <div role="status" className={status === "error" || route.page === "settings" ? "theme-notice" : "visually-hidden"}>
            {status === "success" && t(language, "saved")}
            {status === "error" && (language === "zh" ? "已切换主题，未能写入桌面设置。" : "Theme applied. Could not save to desktop settings.")}
          </div>
        </div>
      </header>
      <main>
        {route.page === "capture" ? <CapturePage key={viewKey} language={language} initialLocal={route.panel === "local"} /> : null}
        {route.page === "strategies" ? (
          <StrategyCenterPage key={viewKey} language={language} initialTab={route.tab} initialLivePage={route.livePage} />
        ) : null}
        {route.page === "settings" ? <SettingsPage key={viewKey} initialAccounts={route.panel === "accounts"} language={language} theme={theme} onTheme={onTheme} /> : null}
      </main>
    </div>
  );
}
