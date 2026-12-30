import { memo, useMemo, useState } from "react";
import type { CandleSeries } from "./api";
import { t, type Language } from "./i18n";

type Props = {
  language: Language;
  series: CandleSeries | null;
  intervalMs: number;
  quality: { status: string; issues?: string[] } | null;
  emptyReason?: string | null;
  orderMs?: number;
};

const WIDTH = 980;
const HEIGHT = 380;
const PAD = { left: 8, right: 74, top: 14, bottom: 34 };

function stamp(ms: number) {
  const date = new Date(ms);
  return Number.isFinite(date.valueOf()) ? date.toISOString().replace("T", " ").replace(/(\.000)?Z$/, " UTC") : "—";
}

function duration(ms: number) {
  return ms % 60_000 === 0 ? `${ms / 60_000} min` : `${ms / 1000} s`;
}

function CandleChartImpl({ language, series, intervalMs, quality, emptyReason, orderMs }: Props) {
  const [hover, setHover] = useState<number | null>(null);
  const geometry = useMemo(() => {
    if (!series || series.candles.length === 0) return null;
    const bars = series.candles;
    let low = Infinity;
    let high = -Infinity;
    let volumeMax = 0;
    for (const bar of bars) {
      low = Math.min(low, Number(bar.low));
      high = Math.max(high, Number(bar.high));
      volumeMax = Math.max(volumeMax, Number(bar.volume ?? 0));
    }
    const pad = (high - low || Math.abs(low) / 100 || 1) * 0.08;
    const innerWidth = WIDTH - PAD.left - PAD.right;
    const plotBottom = HEIGHT - PAD.bottom - (volumeMax > 0 ? 46 : 0);
    // Empty buckets occupy time without implying a source interruption.
    const start = Math.min(bars[0].opened_ms, series.gaps[0]?.[0] ?? Infinity);
    const end = Math.max(bars[bars.length - 1].close_ms + 1, series.gaps.at(-1)?.[1] ?? 0);
    const timeX = (ms: number) => PAD.left + innerWidth * ((ms - start) / (end - start));
    const step = (innerWidth * series.interval_ms) / (end - start);
    const x = (index: number) => timeX(bars[index].opened_ms) + step / 2;
    const blankMs = end - start - bars.length * series.interval_ms;
    const sourceGapMs = series.gaps.reduce((total, [a, b]) => total + b - a, 0);
    const y = (price: number) => plotBottom - ((price - (low - pad)) / (high + pad - (low - pad))) * (plotBottom - PAD.top);
    return { bars, low: low - pad, high: high + pad, step, x, y, plotBottom, volumeMax,
      start, end, timeX, blankMs, sourceGapMs };
  }, [series]);

  if (!series || !geometry) {
    return (
      <div className="chart-empty" role="status">
        <p>{t(language, "emptyChart")}</p>
        {emptyReason ? <code>{emptyReason}</code> : null}
      </div>
    );
  }

  const { bars, x, y, step, plotBottom, volumeMax, timeX, start, end, blankMs, sourceGapMs } = geometry;
  const gapLabel = t(language, "chartSourceGaps");
  const bodyWidth = Math.max(1, Math.min(14, step * 0.62));
  const marker = orderMs==null ? -1 : bars.findIndex(bar=>bar.opened_ms<=orderMs && orderMs<=bar.close_ms);
  const active = hover === null ? null : bars[hover];
  const status = quality?.status ?? "UNKNOWN";

  return (
    <div className="chart">
      <svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} role="img" aria-label={`${t(language, "candles")} · ${bars.length} × ${intervalMs / 1000}s`}>
        <text className="axis" x={PAD.left} y={HEIGHT - 10}>{stamp(start)}</text>
        <text className="axis" textAnchor="end" x={WIDTH - PAD.right} y={HEIGHT - 10}>{stamp(end)}</text>
        {series.gaps.map(([a, b]) => (
          <rect key={a} className="source-gap" x={timeX(a)} width={timeX(b) - timeX(a)}
            y={PAD.top} height={HEIGHT - PAD.bottom - PAD.top} fill="var(--accent)" fillOpacity={0.16}>
            <title>{`${gapLabel} · ${stamp(a)} – ${stamp(b)} · ${duration(b - a)}`}</title>
          </rect>
        ))}
        {[0, 1, 2, 3, 4].map((tick) => {
          const price = geometry.low + ((geometry.high - geometry.low) * tick) / 4;
          const yy = y(price);
          return (
            <g key={tick}>
              <line x1={PAD.left} x2={WIDTH - PAD.right} y1={yy} y2={yy} className="grid" />
              <text x={WIDTH - PAD.right + 6} y={yy + 4} className="axis">
                {price.toFixed(price > 1000 ? 1 : 4)}
              </text>
            </g>
          );
        })}
        <defs>
          <clipPath id={`plot-clip-${series.as_of_ms}`}>
            <rect x={PAD.left} y={PAD.top} width={WIDTH - PAD.left - PAD.right} height={plotBottom - PAD.top} />
          </clipPath>
        </defs>
        <g clipPath={`url(#plot-clip-${series.as_of_ms})`}>
          {bars.map((bar, index) => {
            const up = Number(bar.close) >= Number(bar.open);
            const colour = up ? "var(--candle-up)" : "var(--candle-down)";
            const cx = x(index);
            const openY = y(Number(bar.open));
            const closeY = y(Number(bar.close));
            const top = Math.min(openY, closeY);
            const body = Math.max(1, Math.abs(closeY - openY));
            return (
              <g key={bar.opened_ms} className="bar" onMouseEnter={() => setHover(index)} onMouseLeave={() => setHover(null)}>
                <line x1={cx} x2={cx} y1={y(Number(bar.high))} y2={y(Number(bar.low))} stroke={colour} />
                <rect x={cx - bodyWidth / 2} y={top} width={bodyWidth} height={body} fill={colour} opacity={bar.partial ? 0.55 : 1} />
                <rect x={cx - step / 2} y={PAD.top} width={step} height={plotBottom - PAD.top} fill="transparent" />
              </g>
            );
          })}
        </g>
        {volumeMax > 0
          ? bars.map((bar, index) => {
              const height = (Number(bar.volume ?? 0) / volumeMax) * 40;
              return (
                <rect
                  key={`v-${bar.opened_ms}`}
                  x={x(index) - bodyWidth / 2}
                  y={HEIGHT - PAD.bottom - height}
                  width={bodyWidth}
                  height={height}
                  className="volume"
                />
              );
            })
          : null}
        {marker>=0 && <g pointerEvents="none">
          <line x1={x(marker)} x2={x(marker)} y1={PAD.top} y2={plotBottom} stroke="var(--accent)" strokeDasharray="4 3" strokeWidth={2}/>
          <circle cx={x(marker)} cy={PAD.top} r={5} fill="var(--accent)"/>
        </g>}
        {bars[0]?.partial ? (
          <text x={PAD.left + 2} y={PAD.top + 12} className="edge">
            {t(language, "partial")}
          </text>
        ) : null}
        {bars[bars.length - 1]?.partial ? (
          <text x={WIDTH - PAD.right - 60} y={PAD.top + 12} className="edge">
            {t(language, "partial")}
          </text>
        ) : null}
      </svg>
      {orderMs!=null && <div className="small muted">{marker<0?
        (language==="zh"?"委托时点没有对应行情柱。":"No trade bar at order time."):
        (language==="zh"?"橙线标记委托所在时段。该柱包含事后成交，不能视作决策时已知的价格。":
          "Orange marks the order interval. The bar can include later trades unavailable at decision time.")}</div>}
      <div className="chart-meta">
        <span className={`badge ${status === "COMPLETE" ? "badge-ok" : "badge-warn"}`}>
          {t(language, "quality")}: {status}
        </span>
        <span>{`${bars.length} × ${intervalMs / 1000}s`}</span>
        {blankMs > 0 && <span>{t(language, "timeWithoutBars")} · {duration(blankMs)}</span>}
        {sourceGapMs > 0 && <span className="warn-text">{gapLabel} · {duration(sourceGapMs)}</span>}
        {active ? (
          <span className="readout">
            {stamp(active.opened_ms)} ·{" "}
            {`${t(language, "openPrice")} ${active.open} · ${t(language, "highPrice")} ${active.high} · ${t(language, "lowPrice")} ${active.low} · ${t(language, "closePrice")} ${active.close}`}
            {active.volume !== null ? ` · ${t(language, "volume")} ${active.volume}` : ""}
            {active.partial ? ` · ${t(language, "partial")}` : ""}
            {!active.order_confirmed ? ` · ${t(language, "orderUnconfirmed")}` : ""}
          </span>
        ) : (
          <span className="muted">{t(language, "partialEdges")}</span>
        )}
      </div>
    </div>
  );
}

export const CandleChart = memo(CandleChartImpl);
