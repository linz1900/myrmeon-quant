import type { SavedInstallation } from "../../api";
import type { StrategyMonitorItem } from "./strategyMonitor";

// Numbers only distinguish identical labels within this list. They never identify a command target.
export function instanceLabels<T>(rows: readonly T[], id: (row: T) => string, label: (row: T) => string, zh: boolean) {
  const groups = new Map<string, string[]>();
  for (const row of rows) {
    const name = label(row);
    const keys = groups.get(name) ?? [];
    keys.push(id(row));
    groups.set(name, keys);
  }
  const labels = new Map<string, string>();
  for (const keys of groups.values()) {
    if (keys.length > 1) keys.sort().forEach((key, index) =>
      labels.set(key, zh ? `实例 ${index + 1}` : `Instance ${index + 1}`));
  }
  return labels;
}

export function contractReference(item: StrategyMonitorItem) {
  return item.book ? item.book.contract : item.current?.contract_id;
}

export function installationLabel(row: SavedInstallation) {
  return [row.strategy_id, row.strategy_version, row.stage].filter(Boolean).join(" · ");
}
