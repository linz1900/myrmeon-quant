import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { captureHistory, type CaptureSummary, type TradeChannel } from "../../api";
import { useAutoQuery } from "../../refresh";
import { CandleChart } from "../../CandleChart";
import { EmptyState, StatusBadge } from "../../components/Primitives";
import { t, utc, type Language } from "../../i18n";

const INTERVALS: { label: string; ms: number | null }[] = [
  { label: "auto", ms: null },
  { label: "1s", ms: 1000 },
  { label: "5s", ms: 5000 },
  { label: "15s", ms: 15000 },
  { label: "1m", ms: 60000 },
  { label: "5m", ms: 300000 },
];

export function CaptureHistory({
  language,
  capture,
  stepMs,
  view,
  onStep,
  onView,
}: {
  language: Language;
  capture: CaptureSummary;
  stepMs: number | null;
  view: "candles" | "records";
  onStep: (value: number | null) => void;
  onView: (value: "candles" | "records") => void;
}) {
  // Mounted only while a capture is selected, so it joins the current view automatically.
  const auto = useAutoQuery(true);
  const [channel, setChannel] = useState<TradeChannel | null>(null);
  const history = useQuery({
    queryKey: ["capture-history", capture.key, stepMs, channel],
    queryFn: () => captureHistory(capture.key, stepMs, channel),
    retry: false,
    ...auto,
  });
  const quality = history.data?.market_series?.quality.status;
  const chartVisible = view === "candles" && history.data?.market_series?.series?.candles.length;
  return (
    <section id="capture-history" aria-labelledby="capture-history-title">
      <h2 id="capture-history-title" className="visually-hidden">{t(language, "history")}</h2>
      <div className="capture-tools">
        <div className="segmented" role="group" aria-label={t(language, "history")}>
          {(["candles", "records"] as const).map((name) => (
            <button key={name} aria-pressed={view === name} className={view === name ? "on" : ""} onClick={() => onView(name)}>
              {t(language, name)}
            </button>
          ))}
        </div>
        <label className="inline">
          {t(language, "interval")}
          <select
            value={stepMs === null ? "auto" : String(stepMs)}
            onChange={(event) => onStep(event.target.value === "auto" ? null : Number(event.target.value))}
          >
            {INTERVALS.map((row) => (
              <option key={row.label} value={row.ms === null ? "auto" : String(row.ms)}>
                {row.ms === null ? t(language, "auto") : row.label}
              </option>
            ))}
          </select>
        </label>
        {view === "candles" && <label className="inline">
          {t(language, "chartChannel")}
          <select value={channel ?? "auto"}
            onChange={(event) => setChannel(event.target.value === "auto" ? null : event.target.value as TradeChannel)}>
            <option value="auto">{t(language, "auto")}</option>
            <option value="INDIVIDUAL_TRADE">{t(language, "individualTrades")}</option>
            <option value="TRADE">{t(language, "captureAggregated")}</option>
          </select>
        </label>}
        {view === "candles" && history.data && (
          <dl className="capture-channel">
            <dt>{t(language, "chartSource")}</dt>
            <dd>{history.data.chart_channel && history.data.channels[history.data.chart_channel]
              ? history.data.chart_channel : "—"}</dd>
          </dl>
        )}
        {history.data && !chartVisible && (
          <StatusBadge tone={quality === "COMPLETE" ? "ok" : "warn"}>
            {t(language, "quality")} · {quality ?? "UNKNOWN"}
          </StatusBadge>
        )}
      </div>
      {history.isPending ? (
        <p role="status" className="muted">
          {t(language, "loading")}
        </p>
      ) : null}
      {history.error ? <p className="error">{String(history.error)}</p> : null}
      {history.data ? (
        <>
          <div className="capture-notes small">
            <span className="ok-text" role="status">{t(language, "verifiedArchive")}</span>
            <span className="muted">{t(language, "previewNote")}</span>
          </div>
          {history.data.chart_error ? <p className="error">{history.data.chart_error}</p> : null}
          {view === "candles" ? (
            <CandleChart
              language={language}
              series={history.data.market_series?.series ?? null}
              intervalMs={history.data.market_series?.interval_ms ?? 1000}
              quality={history.data.market_series?.quality ?? null}
              emptyReason={history.data.market_series?.empty_reason ?? history.data.empty_reason}
            />
          ) : history.data.rows.length === 0 ? (
            <EmptyState code={history.data.empty_reason}>{t(language, "noRecords")}</EmptyState>
          ) : (
            <div className="table-wrap">
              <table>
                <caption className="visually-hidden">{t(language, "records")}</caption>
                <thead>
                  <tr>
                    <th scope="col">{t(language, "captureSequence")}</th>
                    <th scope="col">{t(language, "captureChannel")}</th>
                    <th scope="col">{t(language, "captureTime")}</th>
                    <th scope="col">{t(language, "captureOccurrence")}</th>
                    <th scope="col">{t(language, "capturePrice")}</th>
                    <th scope="col">{t(language, "captureSize")}</th>
                  </tr>
                </thead>
                <tbody>
                  {history.data.rows.map((row, index) => {
                    const payload = (row.payload ?? {}) as Record<string, unknown>;
                    return (
                      <tr key={String(row.raw_seq ?? index)}>
                        <td>{String(row.raw_seq ?? "")}</td>
                        <td>{String(row.channel ?? "")}</td>
                        <td>{utc(row.occurred_at_ns as string | number | null)}</td>
                        <td className="mono">{String(row.occurrence ?? "")}</td>
                        <td>{payload.price === undefined ? "" : String(payload.price)}</td>
                        <td>{payload.qty === undefined ? "" : String(payload.qty)}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
          <details className="capture-provenance">
            <summary>{t(language, "captureArchive")}</summary>
            <dl className="facts">
              <div>
                <dt>SHA-256</dt>
                <dd className="mono">{history.data.content_sha256}</dd>
              </div>
              <div>
                <dt>{t(language, "captureSession")}</dt>
                <dd className="mono">{history.data.raw_session}</dd>
              </div>
              <div>
                <dt>{t(language, "records")}</dt>
                <dd>{history.data.records}</dd>
              </div>
              <div>
                <dt>{t(language, "captureChannels")}</dt>
                <dd>{Object.entries(history.data.channels).map(([key, value]) => `${key} ${value}`).join(" · ")}</dd>
              </div>
            </dl>
          </details>
        </>
      ) : null}
    </section>
  );
}
