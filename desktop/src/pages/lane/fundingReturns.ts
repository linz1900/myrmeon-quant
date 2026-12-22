const unit = 100000000n;

export function atoms(value: unknown): bigint | null {
  if (typeof value !== "string" || !/^-?\d{1,31}(?:\.\d{1,8})?$/.test(value)) return null;
  const [whole, part = ""] = value.replace(/^-/, "").split(".");
  return (BigInt(whole) * unit + BigInt(part.padEnd(8, "0"))) * (value.startsWith("-") ? -1n : 1n);
}

export function decimal(value: bigint): string {
  const magnitude = value < 0n ? -value : value;
  const tail = String(magnitude % unit).padStart(8, "0").replace(/0+$/, "");
  return (value < 0n ? "-" : "") + String(magnitude / unit) + (tail ? "." + tail : "");
}

export function percent(net: unknown, base: unknown): string {
  const n = atoms(net), b = atoms(base);
  if (n == null || b == null || b <= 0n) return "—";
  const scaled = ((n < 0n ? -n : n) * 10000n + b / 2n) / b;
  return (n < 0n && scaled > 0n ? "-" : "") + String(scaled / 100n) + "." + String(scaled % 100n).padStart(2, "0") + "%";
}

type StrategyResult = {strategy_id: string; profit: string | null};

export function strategyProfit(books: readonly StrategyResult[]): string | null {
  const owners = new Set<string>();
  let total = 0n;
  for (const book of books) {
    if (book.strategy_id === "desk-tickets") continue;
    const profit = atoms(book.profit);
    if (!book.strategy_id || owners.has(book.strategy_id) || profit == null) return null;
    owners.add(book.strategy_id);
    total += profit;
  }
  return owners.size ? decimal(total) : null;
}

export function profitTarget(base: string | null, rate: string): bigint | null {
  const p = atoms(base);
  if (p == null || p <= 0n || !/^\d{1,6}(?:\.\d{1,2})?$/.test(rate)) return null;
  const bps = atoms(rate)! / 1000000n;
  // A fractional cash atom may not trigger a target early.
  return bps > 0n ? (p * bps + 9999n) / 10000n : null;
}
