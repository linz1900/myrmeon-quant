import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { hashKey, useQueryClient, type QueryKey } from "@tanstack/react-query";

/// Shared refresh *preference* only: each page keeps its own queries, keys and lifecycle.
/// 0 means "off": no periodic polling and no refresh on window restore. The default is off
/// because a periodic refresh repeats whatever the current page reads (including file,
/// Journal and research reads), which is not desirable on constrained machines.
export const REFRESH_OPTIONS = [0, 5_000, 10_000, 30_000, 60_000] as const;
export const DEFAULT_REFRESH_MS = 0;

const STORAGE_KEY = "myrmeon.v1.refreshMs";

type RefreshSettings = {
  intervalMs: number;
  suspended: boolean;
  setIntervalMs: (value: number) => void;
  /// Refresh exactly what the current page, sub-tab and selected object show.
  refreshVisible: () => void;
};

function readInterval(): number {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    // `Number(null)` is 0, which would silently select "off" on a first run.
    if (stored === null) return DEFAULT_REFRESH_MS;
    const value = Number(stored);
    return (REFRESH_OPTIONS as readonly number[]).includes(value) ? value : DEFAULT_REFRESH_MS;
  } catch {
    return DEFAULT_REFRESH_MS;
  }
}

const RefreshContext = createContext<RefreshSettings>({
  intervalMs: DEFAULT_REFRESH_MS,
  suspended: false,
  setIntervalMs: () => undefined,
  refreshVisible: () => undefined,
});

export function RefreshProvider({ children }: { children: ReactNode }) {
  const [intervalMs, setIntervalState] = useState<number>(readInterval);
  const [suspended, setSuspended] = useState(false);
  const queryClient = useQueryClient();

  // One definition of "the current view": every query the visible page/tab/selection has
  // marked as auto-refreshable. Manual refresh, the periodic timer and the restore hook all
  // use it, so their scope cannot drift apart. Only read-only queries are ever marked;
  // trade control, external account verification and network probes are never included.
  const refreshVisible = useCallback(() => {
    void queryClient.invalidateQueries(
      { predicate: (query) => query.meta?.autoRefresh === true, refetchType: "active" },
      // Reuse an in-flight request instead of cancelling and restarting it.
      { cancelRefetch: false },
    );
  }, [queryClient]);

  useEffect(() => {
    try {
      localStorage.setItem(STORAGE_KEY, String(intervalMs));
    } catch {
      // A refused preference write must not break refresh; the in-memory value still applies.
    }
  }, [intervalMs]);

  useEffect(() => {
    if (intervalMs === 0) {
      setSuspended(false);
      return;
    }
    const window = isTauri() ? getCurrentWindow() : null;
    let stopped = false;
    let checking = false;
    let previous = false;
    const update = async () => {
      if (checking || stopped) return;
      checking = true;
      let minimized = false;
      try {
        minimized = window ? await window.isMinimized() : false;
      } catch {
        // Browser visibility remains available if the native status is unavailable.
      } finally {
        checking = false;
      }
      if (stopped) return;
      const next = minimized || document.visibilityState === "hidden";
      setSuspended(next);
      if (previous && !next) refreshVisible();
      previous = next;
    };
    const onVisibility = () => { void update(); };
    document.addEventListener("visibilitychange", onVisibility);
    // WebView2 can stay visible while the native window is minimized.
    const timer = window ? setInterval(onVisibility, 500) : undefined;
    onVisibility();
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", onVisibility);
      if (timer !== undefined) clearInterval(timer);
    };
  }, [refreshVisible, intervalMs]);

  const value = useMemo<RefreshSettings>(
    () => ({
      intervalMs,
      suspended,
      setIntervalMs: (next) =>
        setIntervalState((REFRESH_OPTIONS as readonly number[]).includes(next) ? next : DEFAULT_REFRESH_MS),
      refreshVisible,
    }),
    [intervalMs, refreshVisible, suspended],
  );

  return <RefreshContext.Provider value={value}>{children}</RefreshContext.Provider>;
}

export function useRefreshSettings(): RefreshSettings {
  return useContext(RefreshContext);
}

export function useRefreshVisible(): () => void {
  return useRefreshSettings().refreshVisible;
}

/// TanStack Query options for one read-only query in the current view. `active` follows the
/// existing page/tab/selection state: it enables polling *and* marks the query as part of the
/// current view, so manual refresh covers exactly what is on screen.
export function useAutoQuery(active: boolean): {
  refetchInterval: number | false;
  meta: { autoRefresh: boolean };
} {
  const { intervalMs, suspended } = useRefreshSettings();
  return useMemo(
    () => ({
      refetchInterval: active && intervalMs > 0 && !suspended ? intervalMs : (false as const),
      meta: { autoRefresh: active },
    }),
    [active, intervalMs, suspended],
  );
}

// Only affected read models opt in. Inactive pages become stale without IO.
// A pre-command read cannot establish the result of a later submission.
export function useEconomicRefresh() {
  const client = useQueryClient();
  return useCallback((alreadyRead?: QueryKey) => client.invalidateQueries({
    predicate: query => query.meta?.economic === true && (!alreadyRead || query.queryHash !== hashKey(alreadyRead)),
    refetchType: "active",
  }), [client]);
}
