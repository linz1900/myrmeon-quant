import { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import {
  paperShutdown, paperStart, paperStop, paperStrategyStop, type PaperActionReply,
} from "../../api";
import { t, type Language } from "../../i18n";

type Status = { kind: "ok" | "error"; text: string; raw?: unknown } | null;

function short(value: unknown): string {
  const text = JSON.stringify(value);
  return text.length > 400 ? `${text.slice(0, 400)}…` : text;
}

export function PaperOperations({
  language, laneId, strategyId, stage, onChanged, fundingOpen, toggleFunding,
}: {
  language: Language;
  laneId: string;
  strategyId: string | null;
  stage: string | null;
  fundingOpen: boolean;
  toggleFunding: () => void;
  onChanged: () => void;
}) {
  const [status, setStatus] = useState<Status>(null);

  const report = (label: string) => (reply: PaperActionReply) => {
    if (!reply.available) {
      setStatus({ kind: "error", text: `${label}: ${reply.error ?? "REFUSED"} ${reply.detail ?? ""}`.trim(), raw: reply });
      return;
    }
    setStatus({ kind: "ok", text: `${label}: ${reply.state ?? (reply.pid ? `pid ${reply.pid}` : "OK")}`, raw: reply });
  };
  const failed = (error: unknown) => setStatus({ kind: "error", text: String(error) });

  const start = useMutation({ mutationFn: () => paperStart(laneId).finally(onChanged), onSuccess: report(t(language, "paperStart")), onError: failed });
  const stop = useMutation({
    mutationFn: () => window.confirm(t(language, "paperStopConfirm")) ? paperStop(laneId).finally(onChanged) : Promise.reject(new Error("cancelled")),
    onSuccess: report(t(language, "paperStop")), onError: failed,
  });
  const shutdown = useMutation({
    mutationFn: () => window.confirm(t(language, "paperShutdownConfirm")) ? paperShutdown(laneId).finally(onChanged) : Promise.reject(new Error("cancelled")),
    onSuccess: report(t(language, "paperShutdown")), onError: failed,
  });
  const strategyStop = useMutation({
    mutationFn: () => {
      if (!strategyId) return Promise.reject(new Error(t(language, "paperNoStrategy")));
      return window.confirm(t(language, "paperStrategyStopConfirm")) ? paperStrategyStop(laneId, strategyId).finally(onChanged) : Promise.reject(new Error("cancelled"));
    },
    onSuccess: reply => {
      if (!reply.available) return report(t(language, "paperStrategyStop"))(reply);
      const ack = reply.reply as {strategy?: string; strategy_stopped?: boolean} | undefined;
      const stopped = ack?.strategy === strategyId && ack?.strategy_stopped === true;
      setStatus({kind: stopped ? "ok" : "error", raw: reply, text: stopped
        ? (language === "zh" ? "策略已停止。已有挂单和持仓不会自动撤销或平仓。" : "Strategy stopped. Existing orders and positions remain open.")
        : (language === "zh" ? "尚未确认策略停止，请刷新核对。" : "Stop unconfirmed. Refresh to check the strategy.")});
    }, onError: failed,
  });

  return (
    <div className="paper-actions">
      <button className="ghost" aria-expanded={fundingOpen} onClick={toggleFunding}>
        {language === "zh" ? "模拟资金与风控" : "Paper funds & risk"}
      </button>
      {stage === "STOPPED" || stage === "INSTALLED" ? (
        <details className="account-details paper-more">
          <summary>{stage === "STOPPED" ? (language === "zh" ? "如何重新开启" : "How to restart")
            : (language === "zh" ? "如何开启策略" : "How to activate")}</summary>
          <div className="paper-more-menu">
            <p>{language === "zh" ? "请通过 Agent 提交策略激活申请。已停止的策略需要针对最近一次停止的授权。"
              : "Ask your agent to request activation. Restarting a stopped strategy requires approval for the latest stop."}</p>
            <p className="muted small">{language === "zh" ? "启动通道不会重新激活策略。已执行的单次合同不能重复使用。"
              : "Starting the lane does not reactivate the strategy. A completed one-time contract cannot run again."}</p>
          </div>
        </details>
      ) : (
        <button className="danger" disabled={!strategyId || strategyStop.isPending || stage === "STOPPING"} onClick={() => strategyStop.mutate()}>
          {strategyStop.isPending || stage === "STOPPING" ? (language === "zh" ? "正在停止…" : "Stopping…") : t(language, "paperStrategyStop")}
        </button>
      )}
      <details className="account-details paper-more">
        <summary>{t(language, "paperMoreActions")}</summary>
        <div className="paper-more-menu">
          <p className="muted small">{t(language, "paperChannelOps")}</p>
          <div className="toolbar">
            <button className="ghost" disabled={start.isPending} onClick={() => start.mutate()}>{t(language, "paperStart")}</button>
            <button className="ghost" disabled={stop.isPending} onClick={() => stop.mutate()}>{t(language, "paperStop")}</button>
            <button className="ghost" disabled={shutdown.isPending} onClick={() => shutdown.mutate()}>{t(language, "paperShutdown")}</button>
          </div>
          <p className="muted small">{t(language, "paperAgentInstallHint")}</p>
        </div>
      </details>
      {strategyStop.isPending ? <span role="status">{language === "zh" ? "正在核对策略停止回执…" : "Checking the stop acknowledgement…"}</span> : status ? (
        <>
        <span className={status.kind === "error" ? "error" : "muted small"} role="status">{status.text}</span>
        {status.raw ? <details className="account-details paper-action-status">
          <summary>{status.kind === "error" ? t(language, "paperActionFailed") : t(language, "paperActionResult")}</summary>
          <pre className="diag small">{short(status.raw)}</pre>
        </details> : null}
        </>
      ) : null}
    </div>
  );
}
