import { CapturePage } from "./pages/Capture";
import { StrategyCenterPage } from "./pages/StrategyCenter";
import { SettingsPage } from "./pages/Settings";
import { t, type Language } from "./i18n";
import antMark from "./assets/brand/ant-64.png";
import wordmark from "./assets/brand/myrmeon-quant-wordmark.svg";
import wordmarkDark from "./assets/brand/myrmeon-quant-wordmark-dark.svg";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useRef, useState } from "react";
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

function applyTheme(value: string) {
  const resolved = value === "system"
    ? (window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark")
    : value;
  document.documentElement.dataset.theme = resolved === "light" ? "light" : "dark";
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
  const [theme, setTheme] = useState<string>(() => { try { return localStorage.getItem(THEME_KEY) ?? "dark"; } catch { return "dark"; } });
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
    applyTheme(theme);
  }, [theme]);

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
        <div className="brand">
          <img className="brand-ant" src={antMark} width={30} height={30} alt="" aria-hidden />
          <img className="brand-wordmark wordmark-for-dark" src={wordmarkDark} alt="Myrmeon Quant" />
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
        <div className="lang" role="radiogroup" aria-label={t(language, "language")}>
          <button role="radio" aria-checked={language === "zh"} className={language === "zh" ? "on" : ""} onClick={() => setLanguage("zh")}>
            中文
          </button>
          <button role="radio" aria-checked={language === "en"} className={language === "en" ? "on" : ""} onClick={() => setLanguage("en")}>
            English
          </button>
        </div>
      </header>
      <main>
        {route.page === "capture" ? <CapturePage key={viewKey} language={language} initialLocal={route.panel === "local"} /> : null}
        {route.page === "strategies" ? (
          <StrategyCenterPage key={viewKey} language={language} initialTab={route.tab} initialLivePage={route.livePage} />
        ) : null}
        {route.page === "settings" ? <SettingsPage key={viewKey} initialAccounts={route.panel === "accounts"} language={language} onTheme={(value) => { setTheme(value); try { localStorage.setItem(THEME_KEY, value); } catch { /* display-only preference */ } }} /> : null}
      </main>
    </div>
  );
}
