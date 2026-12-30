import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { experimentRequest } from "../../api";
import { useAutoQuery } from "../../refresh";
import "./portfolio.css";

type Evidence = { id: string; sha256: string };
type Amount = { asset: string; amount: string };
type Summary = {
  venue?: string; account?: string; strategy?: string;
  opening: string | null; closing: string | null;
  covered_opening: string | null; covered_closing: string | null;
  net_flow: string | null; net_gain: string | null; return_pct: string | null; fees: string | null;
  internal_pairs: number; issues: string[];
  native_opening: Amount[]; native_closing: Amount[]; native_fees: Amount[];
  details?: {
    quote: string; posted_realized: string | null; unrealized_before_fees?: string | null;
    pending: Amount[]; debt: Amount[];
    lots: { asset: string; quantity: string; cost: string; entry_fee: string | null }[];
  };
};
type Mark = {
  asset: string; direction: "DIRECT" | "INVERSE"; rate: string; source: string;
  observed_ns: string; available_ns: string; max_age_ns: string; cutoff_ns: string;
};
type Report = {
  schema: "myrmeon-portfolio-returns/1"; experiment_id: string; sha256: string;
  currency: string; start_ns: string; end_ns: string; method: "MODIFIED_DIETZ";
  portfolio: Summary; accounts: Summary[]; venues: Summary[]; strategies: Summary[]; books: Summary[];
  marks: Mark[];
};

const text = (v: unknown) => typeof v === "string" && !!v.trim();
const decimal = (v: unknown) => typeof v === "string" && /^-?\d+(\.\d+)?$/.test(v);
const time = (v: unknown) => typeof v === "string" && /^\d{1,19}$/.test(v);
const amounts = (rows: Amount[]) => Array.isArray(rows) && rows.every(v => text(v?.asset) && decimal(v.amount));

function validRow(row: Summary) {
  const d = row?.details;
  return row && [row.opening, row.closing, row.covered_opening, row.covered_closing,
    row.net_flow, row.net_gain, row.return_pct, row.fees].every(v => v === null || decimal(v))
    && [row.native_opening, row.native_closing, row.native_fees].every(amounts)
    && Number.isSafeInteger(row.internal_pairs) && row.internal_pairs >= 0
    && Array.isArray(row.issues) && row.issues.every(text)
    && (d === undefined || (text(d?.quote) && (d.posted_realized === null || decimal(d.posted_realized))
      && (d.unrealized_before_fees == null || decimal(d.unrealized_before_fees))
      && amounts(d.pending) && amounts(d.debt) && Array.isArray(d.lots)
      && d.lots.every(lot => text(lot?.asset) && [lot.quantity, lot.cost].every(decimal)
        && (lot.entry_fee === null || decimal(lot.entry_fee)))));
}

// Keep the original evidence index. Other files may precede the portfolio in the same experiment.
export async function readPortfolio(experiment: string, evidence: Evidence[], index: number) {
  const ref = evidence[index];
  if (!ref?.id.toLowerCase().endsWith(".portfolio.json") || !/^[a-f0-9]{64}$/.test(ref.sha256)) {
    throw Error("PORTFOLIO_EVIDENCE_INVALID");
  }
  const report = await experimentRequest<Report>("read", { experiment_id: experiment, portfolio: { evidence: index } });
  if (report?.experiment_id !== experiment || report.sha256 !== ref.sha256) {
    throw Error("PORTFOLIO_IDENTITY_MISMATCH");
  }
  if (report.schema !== "myrmeon-portfolio-returns/1" || report.method !== "MODIFIED_DIETZ"
    || !text(report.currency) || !time(report.start_ns) || !time(report.end_ns)
    || BigInt(report.start_ns) >= BigInt(report.end_ns) || !validRow(report.portfolio)
    || ![report.accounts, report.strategies, report.venues, report.books].every(rows =>
      Array.isArray(rows) && rows.every(validRow))
    || !report.accounts.every(r => text(r.venue) && text(r.account))
    || !report.venues.every(r => text(r.venue)) || !report.strategies.every(r => text(r.strategy))
    || !report.books.every(r => text(r.venue) && text(r.account) && text(r.strategy))
    || !Array.isArray(report.marks) || !report.marks.every(m => text(m?.asset) && text(m.source)
      && (m.direction === "DIRECT" || m.direction === "INVERSE") && decimal(m.rate)
      && [m.observed_ns, m.available_ns, m.max_age_ns, m.cutoff_ns].every(time))) {
    throw Error("PORTFOLIO_RESPONSE_INVALID");
  }
  return report;
}

const reasons: Record<string, [string, string]> = {
  MISSING_PRICE: ["缺少价格或汇率", "Missing price or FX rate"],
  STALE_PRICE: ["价格或汇率已过期", "Stale price or FX rate"],
  NOT_VISIBLE: ["估值时尚不可用", "Unavailable at valuation time"],
  CONFLICTING_PRICE: ["报价冲突", "Conflicting quotes"],
  MISSING_OPENING: ["缺少期初余额", "Missing opening balances"],
  MISSING_CLOSING: ["缺少期末余额", "Missing closing balances"],
  MISSING_FLOWS: ["资金流不完整", "Incomplete cash flows"],
  MISSING_FEES: ["费用不完整", "Incomplete fees"],
  UNMATCHED_TRANSFER: ["内部转账未配对", "Unmatched transfer"],
  TRANSFER_CONFLICT: ["转账记录冲突", "Conflicting transfers"],
  UNRESOLVED_POSTING: ["入账状态未确定", "Unresolved posting"],
  NONPOSITIVE_CAPITAL: ["加权本金非正，收益率不可用", "Nonpositive weighted capital"],
};

function reason(issue: string, zh: boolean) {
  const [key, ...assets] = issue.split(":");
  return Object.hasOwn(reasons, key) ? [reasons[key][zh ? 0 : 1], ...assets].join(" · ") : issue;
}

// The service owns all valuations. Keep decimal strings intact, including sub-cent fees.
function timestamp(ns: string) {
  const seconds = Number(ns.slice(0, -9));
  const fraction = ns.padStart(9, "0").slice(-9).replace(/0+$/, "");
  return new Date(seconds * 1000).toISOString().slice(0, 19).replace("T", " ") + (fraction ? "." + fraction : "");
}
function native(rows: Amount[]) {
  return rows.map(v => v.amount + " " + v.asset).join(" · ") || "—";
}
function owner(row: Summary) {
  return [row.venue, row.account, row.strategy].filter(Boolean).join(" · ");
}

function PortfolioView({ report, zh }: { report: Report; zh: boolean }) {
  const t = (cn: string, en: string) => zh ? cn : en;
  const groups = {
    accounts: t("账户", "Accounts"), strategies: t("策略", "Strategies"),
    venues: t("场所", "Venues"), books: t("账本", "Books"),
  };
  const [group, setGroup] = useState<keyof typeof groups>("accounts");
  const totals = report.portfolio;
  const balance = (total: string | null, covered: string | null, assets: Amount[]) => <td>
    {total ?? "—"}
    {total === null && covered !== null && <small className="portfolio-gap">{t("仅已估值部分 ", "Priced only ")}{covered}</small>}
    {assets.length > 0 && <small>{native(assets)}</small>}
  </td>;
  return <>
    <div className="entry-head">
      <strong>{report.currency} · {t("修正迪茨法", "Modified Dietz")}</strong>
      <span className="muted small">{timestamp(report.start_ns)} – {timestamp(report.end_ns)} UTC</span>
    </div>
    <div className="toolbar" role="group" aria-label={t("收益明细分组", "Return breakdown")}>
      {(Object.keys(groups) as (keyof typeof groups)[]).map(key =>
        <button type="button" className={key === group ? "ghost on" : "ghost"}
          key={key} aria-pressed={group === key} onClick={() => setGroup(key)}>
          {groups[key]} · {report[key].length}
        </button>)}
    </div>
    <div className="table-wrap">
      <table aria-label={t("组合收益与原币明细", "Portfolio returns and native balances")}>
        <thead><tr>
          <th scope="col">{groups[group]}</th>
          <th scope="col">{t("净收益", "Net gain")}</th><th scope="col">{t("收益率", "Return")}</th>
          <th scope="col">{t("期初", "Opening")}</th><th scope="col">{t("期末", "Closing")}</th>
          <th scope="col">{t("净流入", "Net flow")}</th><th scope="col">{t("已含费用", "Fees included")}</th>
          <th scope="col">{t("内部转账对数", "Internal pairs")}</th>
        </tr></thead>
        <tbody>{[totals, ...report[group]].map((row, index) =>
          <tr key={index}>
            <th scope="row">{index ? owner(row) : t("全部账户", "Portfolio")}
              {row.issues.length > 0 && <small className="portfolio-gap">
                {row.issues.map(s => reason(s, zh)).join(" / ")}
              </small>}
            </th>
            <td>{row.net_gain ?? "—"}</td>
            <td>{row.return_pct === null ? "—" : row.return_pct + "%"}</td>
            {balance(row.opening, row.covered_opening, row.native_opening)}
            {balance(row.closing, row.covered_closing, row.native_closing)}
            <td>{row.net_flow ?? "—"}</td>
            <td>{row.fees ?? "—"}{row.native_fees.length > 0 && <small>{native(row.native_fees)}</small>}</td>
            <td>{row.internal_pairs}</td>
          </tr>)}</tbody>
      </table>
    </div>
    <p className="muted small">{t(
      "主行以 " + report.currency + " 计价，下方列出原币。费用已计入净收益。组内配对转账不计收益，跨组转账按各组资金流处理。缺失估值以 — 标示。",
      "Values in " + report.currency + " with native amounts below. Net gain includes fees. Matched internal transfers are excluded within each group. Transfers across groups count as flows. A dash marks unavailable values."
    )}</p>
    {report.books.some(row => row.details) && <details>
      <summary>{t("持仓成本、待交割与债务", "Lot costs, pending settlement and debt")}</summary>
      <div className="table-wrap"><table>
        <thead><tr>
          <th>{t("账本", "Book")}</th><th>{t("已入账已实现损益", "Posted realized P&L")}</th>
          <th>{t("未平仓浮盈亏（费前）", "Unrealized P&L before fees")}</th>
          <th>{t("应收 (+) / 应付 (−)", "Receivable (+) / payable (−)")}</th>
          <th>{t("债务", "Debt")}</th><th>{t("持仓批次 · 成本 · 入场费", "Lot · Cost · Entry fee")}</th>
        </tr></thead>
        <tbody>{report.books.map((row, index) => {
          const d = row.details;
          return d && <tr key={index}>
            <th scope="row">{owner(row)}</th>
            <td>{d.posted_realized === null ? "—" : d.posted_realized + " " + d.quote}</td>
            <td>{d.unrealized_before_fees == null ? "—" : d.unrealized_before_fees + " " + d.quote}</td>
            <td>{native(d.pending)}</td><td>{native(d.debt)}</td>
            <td>{d.lots.length ? d.lots.map((lot, i) =>
              <div key={i}>{lot.quantity} {lot.asset} · {lot.cost} {d.quote} · {lot.entry_fee === null ? "—" : lot.entry_fee + " " + d.quote}</div>) : "—"}</td>
          </tr>;
        })}</tbody>
      </table></div>
      <p className="muted small">{t("仅列有持仓明细的归档账本。已入账损益可能尚未扣除入场费。",
        "Only archived books with position details are shown. Posted P&L may exclude entry fees.")}</p>
    </details>}
    <details>
      <summary>{t("价格与汇率依据", "Price and FX sources")} · {report.marks.length}</summary>
      {report.marks.length > 0 && <div className="table-wrap"><table>
        <thead><tr>
          <th>{t("报价方向", "Quoted rate")}</th><th>{t("来源", "Source")}</th>
          <th>{t("观测时间", "Observed")} · UTC</th><th>{t("可用时间", "Available")} · UTC</th>
          <th>{t("最长有效期", "Max age")} · ns</th><th>{t("估值时点", "Valuation cutoff")} · UTC</th>
        </tr></thead>
        <tbody>{report.marks.map((m, i) => <tr key={i}>
          <th scope="row">1 {m.direction === "DIRECT" ? m.asset : report.currency} = {m.rate} {m.direction === "DIRECT" ? report.currency : m.asset}</th>
          <td>{m.source}</td><td>{timestamp(m.observed_ns)}</td><td>{timestamp(m.available_ns)}</td>
          <td>{m.max_age_ns}</td><td>{timestamp(m.cutoff_ns)}</td>
        </tr>)}</tbody>
      </table></div>}
      <p className="muted small">SHA-256 · {report.sha256}</p>
    </details>
  </>;
}

export function PortfolioReturns({ experiment, evidence, zh }: {
  experiment: string; evidence: Evidence[]; zh: boolean;
}) {
  const files = evidence.map((item, index) => ({ ...item, index }))
    .filter(item => item.id.toLowerCase().endsWith(".portfolio.json"));
  const [selection, choose] = useState<number>();
  const ref = files.find(item => item.index === selection) ?? files[0];
  const auto = useAutoQuery(!!ref);
  const query = useQuery({
    queryKey: ["portfolio-returns", experiment, ref?.index, ref?.sha256],
    queryFn: () => readPortfolio(experiment, evidence, ref.index),
    enabled: !!ref, retry: false, gcTime: 0, ...auto,
  });
  if (!ref) return null;
  return <section className="entry-context portfolio-returns">
    <div className="entry-head">
      <h3>{zh ? "跨账户组合收益" : "Cross-account returns"}</h3>
      <span className="muted small">
        {zh ? "外部模拟" : "External simulation"}
        {query.isSuccess && (zh ? " · 文件摘要已核验" : " · File digest verified")}
      </span>
    </div>
    <div className="toolbar">
      {files.length > 1
        ? <select aria-label={zh ? "组合证据文件" : "Portfolio evidence"} value={ref.index}
          onChange={e => choose(Number(e.target.value))}>
          {files.map(item => <option key={item.index} value={item.index}>{item.id}</option>)}
        </select>
        : <span className="small">{ref.id}</span>}
    </div>
    {query.isFetching && <p role="status">{zh ? "正在核对组合记录…" : "Checking portfolio records…"}</p>}
    {query.isError && <p role="alert" className="error">
      {zh ? "组合记录核验失败，收益不可用。" : "Portfolio verification failed. Returns unavailable."} {String(query.error)}
      {" "}<button type="button" onClick={() => void query.refetch()}>{zh ? "重新核对" : "Check again"}</button>
    </p>}
    {query.isSuccess && <PortfolioView key={ref.sha256} report={query.data} zh={zh}/>}
  </section>;
}
