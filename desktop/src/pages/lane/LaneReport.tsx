import { percent } from "./fundingReturns";
import { Orders, Decision } from "./OrderActivity";
import { useMemo, type ReactNode } from "react";
import { t, type Language } from "../../i18n";

type Row = Record<string, unknown>;

function text(value: unknown): string {
  if (value === null || value === undefined || value === "") return "—";
  return String(value);
}

function number(value: unknown): number | null {
  if (value === null || value === undefined || value === "") return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}

function amount(value: unknown): string {
  const parsed = number(value);
  if (parsed === null) return text(value);
  return parsed.toLocaleString(undefined, { maximumFractionDigits: 8 });
}

function stamp(value: unknown): string {
  const parsed = number(value);
  if (parsed === null) return text(value);
  const ms = parsed > 1e15 ? parsed / 1e6 : parsed;
  const date = new Date(ms);
  return Number.isFinite(date.getTime()) ? date.toISOString().replace("T", " ").slice(0, 19) : "—";
}

function isRow(value: unknown): value is Row {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function rowsOf(value: unknown): Row[] {
  return Array.isArray(value) ? value.filter(isRow) : [];
}

export function Metric({ label, value, tone, note }: { label: string; value: ReactNode; tone?: string; note?: string }) {
  return (
    <div className={`lane-metric ${tone ?? ""}`}>
      <span>{label}</span>
      <strong>{value}</strong>
      {note ? <em>{note}</em> : null}
    </div>
  );
}

function Table({ columns, rows }: { columns: [string, (row: Row) => ReactNode][]; rows: Row[] }) {
  return (
    <div className="table-wrap">
      <table>
        <thead>
          <tr>{columns.map(([label]) => <th key={label} scope="col">{label}</th>)}</tr>
        </thead>
        <tbody>
          {rows.map((row, index) => (
            <tr key={String(row.id ?? row.fill_digest ?? row.asset ?? index)}>
              {columns.map(([label, render]) => <td key={label}>{render(row)}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Raw({ value, label }: { value: unknown; label: string }) {
  return (
    <details className="account-details">
      <summary>{label}</summary>
      <pre className="diag small">{JSON.stringify(value, null, 2)}</pre>
    </details>
  );
}

export function FillsChart({ fills, language }: { fills: Row[]; language: Language }) {
  const zh = language === "zh";
  const points = useMemo(() => {
    const ordered = [...fills]
      .map((row) => ({ at: number(row.at_ns), notional: (number(row.price) ?? 0) * (number(row.qty) ?? 0) }))
      .filter((row) => row.at !== null)
      .sort((a, b) => (a.at as number) - (b.at as number));
    let value = 0;
    return ordered.map((row, index) => {
      value += row.notional;
      return { index, at: row.at as number, notional: value, count: index + 1 };
    });
  }, [fills]);
  if (points.length < 2) return null;
  const width = 640;
  const height = 140;
  const min = points[0].at;
  const max = points[points.length - 1].at || min + 1;
  const top = Math.max(...points.map((point) => point.notional), 1);
  const path = points
    .map((point) => {
      const x = ((point.at - min) / (max - min || 1)) * (width - 20) + 10;
      const y = height - 14 - (point.notional / top) * (height - 28);
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");
  return (
    <div className="lane-chart">
      <div className="section-head">
        <h4>{zh ? "累计成交额" : "Cumulative traded value"}</h4>
        <span className="muted small">{points.length}{zh ? " 笔" : " fills"}</span>
      </div>
      <svg viewBox={`0 0 ${width} ${height}`} role="img" aria-label={zh ? "累计成交额随时间变化" : "Cumulative traded value over time"}>
        <polyline points={path} fill="none" stroke="var(--accent)" strokeWidth="2" />
        <line x1="10" y1={height - 14} x2={width - 10} y2={height - 14} stroke="var(--border)" strokeWidth="1" />
      </svg>
      <p className="muted small">{`${stamp(points[0].at)} – ${stamp(points[points.length - 1].at)} UTC`}</p>
    </div>
  );
}

export function LaneReport({
  language, section, data, view,
}: {
  language: Language;
  section: string;
  data: unknown;
  view?: unknown;
}) {
  const rows = rowsOf(data);
  const object = isRow(data) ? data : null;

  let body: ReactNode = null;

  if (section === "fills" && rows.length) {
    body = (
      <>
        <FillsChart fills={rows} language={language} />
        <Table
          columns={[
            [t(language, "laneTime"), (row) => <span className="mono">{stamp(row.at_ns)}</span>],
            [t(language, "lanePrice"), (row) => <span className="mono">{text(row.price)}</span>],
            [t(language, "laneQty"), (row) => <span className="mono">{text(row.qty)}</span>],
            [t(language, "laneFee"), (row) => <span className="mono">{text(row.fee)} {text(row.fee_asset)}</span>],
            [t(language, "laneInstrument"), (row) => text(row.instrument)],
          ]}
          rows={rows}
        />
      </>
    );
  } else if (section === "orders" && rows.length) {
    body = <Orders rows={rows} language={language}/>;
  } else if (section === "positions" && rows.length) {
    body = (
      <Table
        columns={[
          [t(language, "laneAsset"), (row) => text(row.asset)],
          [t(language, "laneQty"), (row) => <span className="mono">{text(row.qty)}</span>],
          [t(language, "laneCost"), (row) => <span className="mono">{text(row.cost)}</span>],
          [t(language, "laneProduct"), (row) => text(row.product)],
        ]}
        rows={rows}
      />
    );
  } else if (section === "decisions" && rows.length) {
    body = (
      <Table
        columns={[
          [t(language, "laneOrdinal"), (row) => <span className="mono">{text(row.ordinal)}</span>],
          [t(language, "laneAction"), (row) => {
            const actions = Array.isArray(row.actions) ? row.actions.filter(isRow) : [];
            return actions.length
              ? actions.map((action) => `${text(action.side)} ${text(action.qty)} @ ${text(action.price)}`).join(" · ")
              : text(row.kind);
          }],
          [t(language, "laneKind"), (row) => <Decision row={row} language={language}/>],
        ]}
        rows={rows}
      />
    );
  } else if (section === "performance" && object) {
    const metrics = isRow(object.execution_metrics) ? object.execution_metrics : {};
    body = (
      <>
        <div className="lane-metrics">
          <Metric label={t(language, "laneFills")} value={amount(metrics.fills)} />
          <Metric label={t(language, "laneOrders")} value={amount(metrics.orders)} />
          <Metric label={t(language, "laneFees")} value={text(object.fees_paid)} />
          <Metric label={t(language, "laneNetPnl")} value={text(object.net_realized_pnl)} />
          {object.closed_entry_cost != null && <Metric
            label={language === "zh" ? "已平仓持仓回报率 · FIFO 费前" : "Closed return · FIFO before fees"}
            value={percent(object.gross_realized_pnl, object.closed_entry_cost)} />}
          <Metric label={t(language, "laneBought")} value={text(object.lifetime_bought)} />
          <Metric label={t(language, "laneSold")} value={text(object.lifetime_sold)} />
        </div>
      </>
    );
  } else if (section === "fees" && object) {
    const perAsset = rowsOf(object.fees_paid_by_asset ?? object.fees_by_asset);
    body = (
      <>
        <div className="lane-metrics">
          <Metric label={t(language, "laneQuoteFees")} value={`${text(object.quote_fees)} ${text(object.quote_asset)}`} />
          <Metric label={t(language, "laneOtherFees")} value={rowsOf(object.non_quote_fees).length} />
        </div>
        {perAsset.length ? (
          <Table
            columns={[
              [t(language, "laneAsset"), (row) => text(row.asset)],
              [t(language, "laneAmount"), (row) => <span className="mono">{text(row.amount)}</span>],
            ]}
            rows={perAsset}
          />
        ) : null}
      </>
    );
  } else if (section === "risk" && object) {
    const keys = ["max_order_notional", "max_in_flight_notional", "max_open_orders", "min_order_notional", "quote_asset"];
    body = (
      <div className="lane-metrics">
        {keys.filter((key) => object[key] !== undefined).map((key) => (
          <Metric key={key} label={key.replaceAll("_", " ")} value={text(object[key])} />
        ))}
      </div>
    );
  } else if (rows.length) {
    const keys = Object.keys(rows[0]).filter((key) => !key.endsWith("_digest") && !key.endsWith("_sha256") && !key.includes("_id")).slice(0, 6);
    body = (
      <Table
        columns={keys.map((key) => [key.replaceAll("_", " "), (row: Row) => text(row[key])])}
        rows={rows}
      />
    );
  } else if (object) {
    const scalars = Object.entries(object).filter(([, value]) => value === null || typeof value !== "object");
    body = scalars.length ? (
      <div className="lane-metrics">
        {scalars.slice(0, 10).map(([key, value]) => (
          <Metric key={key} label={key.replaceAll("_", " ")} value={text(value)} />
        ))}
      </div>
    ) : null;
  }

  return (
    <div className="lane-report">
      {!rows.length && !object ? <p className="muted">{t(language, "laneNoRecords")}</p> : null}
      {body}
      <Raw value={view ?? data} label={t(language, "laneRawJson")} />
    </div>
  );
}
