// Fixed destinations understood by the open_workbench MCP tool. Keep this list in
// sync with mcp/myrmeon_mcp_workbench_open.py; the Rust host only forwards one of
// these names and never a URL or arbitrary route.

export const WORKBENCH_PAGES = [
  "home",
  "strategies",
  "backtest",
  "paper",
  "live",
  "proposals",
  "orders",
  "settings",
] as const;

export type WorkbenchPage = (typeof WORKBENCH_PAGES)[number];
export type TopPage = "capture" | "strategies" | "settings";
export type StrategyTab = "strategies" | "experiments" | "reports" | "paper" | "live";
export type ManualLivePage = "order" | "import" | "inbox" | "manage" | "history" | "funding";

export type WorkbenchRoute = {
  page: TopPage;
  panel?: "local" | "accounts";
  tab?: StrategyTab;
  livePage?: ManualLivePage;
  /** Request id of an MCP open request; remounts the destination even if it is already shown. */
  navigation?: string;
};

export type WorkbenchOpenRequest = {
  request_id: string;
  page: WorkbenchPage;
  focus: boolean;
};

export const WORKBENCH_OPEN_EVENT = "myrmeon:open-workbench";

export function isWorkbenchPage(value: unknown): value is WorkbenchPage {
  return typeof value === "string" && (WORKBENCH_PAGES as readonly string[]).includes(value);
}

export function routeForPage(page: WorkbenchPage, navigation?: string): WorkbenchRoute {
  let route: WorkbenchRoute;
  switch (page) {
    case "strategies":
      route = { page: "strategies", tab: "strategies" };
      break;
    case "backtest":
      route = { page: "strategies", tab: "experiments" };
      break;
    case "paper":
      route = { page: "strategies", tab: "paper" };
      break;
    case "live":
      route = { page: "strategies", tab: "live" };
      break;
    case "proposals":
      route = { page: "strategies", tab: "live", livePage: "inbox" };
      break;
    case "orders":
      route = { page: "strategies", tab: "live", livePage: "history" };
      break;
    case "settings":
      route = { page: "settings" };
      break;
    case "home":
    default:
      route = { page: "capture" };
      break;
  }
  return navigation ? { ...route, navigation } : route;
}

// The existing hash is the browser/deep-link surface. #/research remains an alias
// for the strategy center; the new page names can also be opened as deep links.
export function routeFromHash(hash: string): WorkbenchRoute {
  const value = hash.replace(/^#\/?/, "");
  const top = value.split(/[/?]/, 1)[0] ?? "";
  if (value === "capture/local") return { page: "capture", panel: "local" };
  if (value === "settings/accounts") return { page: "settings", panel: "accounts" };
  if (top === "research") return routeForPage("strategies");
  if (top === "capture") return routeForPage("home");
  return isWorkbenchPage(top) ? routeForPage(top) : routeForPage("home");
}
