import type { CaptureSummary } from "../../api";
import { StatusBadge } from "../../components/Primitives";
import { t, utc, type Language } from "../../i18n";

export function CaptureCard({
  language,
  capture,
  active,
  onOpen,
}: {
  language: Language;
  capture: CaptureSummary;
  active: boolean;
  onOpen: () => void;
}) {
  const healthy = capture.status === "ENDED" && capture.verified;
  const statusKey = `captureStatus_${capture.status}`;
  const label = t(language, statusKey);
  return (
    <article className="capture-row" aria-labelledby={`capture-${capture.key}`}>
      <div className="capture-name">
        <header>
          <h2 id={`capture-${capture.key}`}>{capture.instrument ?? "—"}</h2>
          <StatusBadge tone={healthy ? "ok" : "warn"}>
            {label === statusKey ? capture.status : label}
          </StatusBadge>
        </header>
        <div className="secondary">{capture.venue ?? "—"} · {capture.feed ?? "—"}</div>
        <div className="muted small">{capture.capture_id}</div>
      </div>
      <dl className="capture-times">
        <div><dt>{t(language, "started")}</dt><dd>{utc(capture.started_at_ns)}</dd></div>
        <div><dt>{t(language, "latestMarket")}</dt><dd>{utc(capture.last_market_at_ns)}</dd></div>
      </dl>
      <dl className="capture-counts">
        {([
          ["individualTrades", capture.individual_trades],
          ["bookRecords", capture.book_records],
          ["captureGaps", capture.source_gaps],
          ["captureReconnects", capture.reconnects],
        ] as const).map(([key, count]) => (
          <div key={key}>
            <dt>{t(language, key)}</dt>
            <dd className={key === "captureGaps" && count ? "warn-text" : ""}>
              {count?.toLocaleString("en-US") ?? "—"}
            </dd>
          </div>
        ))}
      </dl>
      <div className="capture-access">
        <span className={capture.verified ? "ok-text" : "warn-text"}>
          {t(language, capture.verified ? "verified" : "notVerified")}
        </span>
        {(capture.verified || active) && (
          <button className="ghost" aria-expanded={active} aria-controls={active ? "capture-history" : undefined}
            onClick={onOpen}>
            {t(language, active ? "captureClose" : "viewData")}
            <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true" fill="none"
              stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
              <path d="M3 6l5 5 5-5" />
            </svg>
          </button>
        )}
      </div>
      {capture.error ? <p className="error">{capture.error}</p> : null}
    </article>
  );
}
