import { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { paperTransition, type PaperTransitionReply, type SavedInstallation } from "../../api";
import type { Language } from "../../i18n";

type Props = {
  language: Language;
  laneId: string;
  installation: SavedInstallation;
  onChanged: () => void;
};

export function PaperTransition({ language, laneId, installation, onChanged }: Props) {
  const t = (zh: string, en: string) => language === "zh" ? zh : en;
  const resume = installation.stage === "PAUSED";
  const [command, setCommand] = useState(() => "desk-" + crypto.randomUUID().replaceAll("-", ""));
  const [approval, setApproval] = useState("");
  const [gateway, setGateway] = useState("");
  const [reply, setReply] = useState<PaperTransitionReply>();
  const { strategy_id: strategy, run_digest: run } = installation;
  const review = reply?.available && reply.state === "REVIEWED" ? reply : undefined;
  const accepted = reply?.available && reply.state === (resume ? "RESUME_LAUNCHED" : "PAUSE_PENDING");
  const reason = reply?.error ?? reply?.reason;
  const awaitingApproval = reason === "RESUME_APPROVAL_REQUIRED";
  const confirmed = review?.approved === true && reason === "READY" && review.command_id === command
    && (!resume || !!approval) && !!review.digest && /^[a-f0-9]{64}$/.test(review.digest);

  const transition = useMutation({
    retry: false,
    mutationFn: async (submit: boolean) => {
      if (!run || (submit && !confirmed)) throw Error("PAPER_REVIEW_CHANGED");
      return paperTransition({
        laneId, strategyId: strategy, runDigest: run, commandId: command,
        operation: resume ? "resume-paused-strategy" : "pause-strategy",
        approvalRef: resume && approval ? approval : null,
        gatewayApprovalRef: resume && gateway ? gateway : null,
        confirmedDigest: submit ? review!.digest! : null,
      });
    },
    onSuccess: (result, submit) => {
      if (result.command_id !== command || (result.available && result.state !==
          (submit ? (resume ? "RESUME_LAUNCHED" : "PAUSE_PENDING") : "REVIEWED"))) {
        setReply({ available: false, command_id: command, error: submit ? "PAPER_OUTCOME_UNCONFIRMED" : "PAPER_REVIEW_MISMATCH" });
        return;
      }
      if (resume && result.state === "REVIEWED" && result.gateway_approval_ref) setGateway(result.gateway_approval_ref);
      setReply(result);
    },
    onError: (error, submit) => setReply({
      available: false, command_id: command, error: submit ? "PAPER_OUTCOME_UNCONFIRMED" : String(error),
    }),
    onSettled: (_, __, submit) => { if (submit) onChanged(); },
  });
  const field = (label: string, value: string, update: (s: string) => void) =>
    <label>{label}<input value={value} maxLength={128} autoComplete="off" disabled={transition.isPending}
      onChange={e => { setReply(undefined); update(e.target.value.trim()); }}/></label>;

  if (!installation.current || (!resume && installation.stage !== "ACTIVE")) return null;
  if (installation.transition_blocked) return <span className="muted small">
    {t("暂停和恢复仅适用于支持检查点重启的本地模拟现货策略。",
        "Pause and resume require a local PAPER Spot strategy with checkpoint recovery.")}
  </span>;
  if (!run) return <span className="muted small">
    {t("缺少安装实例凭据，无法核对暂停或恢复。", "Installation evidence is missing. Pause and resume are unavailable.")}
  </span>;
  return <details className="account-details paper-more">
    <summary>{resume ? t("核对恢复条件", "Review resumption") : t("核对暂停条件", "Review pause")}</summary>
    <div className="paper-more-menu paper-transition">
      <strong>{strategy} · {installation.strategy_version}</strong>
      <p className="muted small">{resume
        ? t("需要原实例的有效人工审批。恢复时先核对暂停期间的成交，确认成功后才能发送新订单。",
          "Resume requires approval for this installation. New orders stay blocked until the Worker verifies missed fills.")
        : t("暂停将阻止新指令。已有订单仍可能成交，仓位和待结算款项保留。",
          "Pausing blocks new instructions. Existing orders may fill. Positions and unsettled amounts remain.")}</p>
      {accepted ? <p role="status">{resume
        ? t("已启动恢复核验，请刷新确认最终状态。", "Verification started. Refresh to check the final state.")
        : t("已受理暂停，等待最终检查点。请刷新确认。", "Pause requested. Refresh to check the final checkpoint.")}
        <br/>{command}</p> : <>
        {field(t("命令编号", "Command ID"), command, setCommand)}
        {resume && <>
          {field(t("策略恢复审批编号", "Worker approval reference"), approval, setApproval)}
          {field(t("共享网关审批编号（如需）", "Shared gateway approval reference, if needed"), gateway, setGateway)}
        </>}
        {review && <>
          <p className="muted small">{t("授权代次", "Authorization generation")} {review.generation}
            {" · "}{t("服务周期", "Service epoch")} {review.service_epoch}</p>
          <code>{review.digest}</code>
        </>}
        {awaitingApproval && <p>{gateway
          ? t("需要分别确认策略与共享网关审批。审批后填入编号并重新核对。",
            "Approve the Worker and shared gateway separately. Enter the references and check again.")
          : t("请先审批此请求，再填入审批编号重新核对。",
            "Approve this request, then enter the reference and check again.")}</p>}
        {awaitingApproval && review?.approval_command && <label>
          {t("操作员审批命令（PowerShell）", "Operator approval command (PowerShell)")}
          <textarea rows={4} readOnly value={review.approval_command}/></label>}
        {reason && !awaitingApproval && reason !== "READY" && <p role="alert">
          {reason === "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED"
            ? t("请填入此审批对应的独立网关审批编号。", "Enter the separate gateway reference for this approval.")
            : reason === "PAPER_OUTCOME_UNCONFIRMED"
            ? t("未确认回执，请按原命令编号核对状态。", "Receipt unconfirmed. Check status using the original command ID.")
            : t("暂不可操作，请刷新后核对原因。", "Unavailable. Refresh and check the reason.")} {reason}</p>}
        <div className="toolbar">
          <button type="button" className="ghost" disabled={!command || transition.isPending}
            onClick={() => transition.mutate(false)}>{t("核对当前实例", "Check installation")}</button>
          {confirmed && <button type="button" disabled={transition.isPending} onClick={() => transition.mutate(true)}>
            {resume ? t("确认恢复策略", "Confirm resume") : t("确认暂停策略", "Confirm pause")}</button>}
        </div>
      </>}
    </div>
  </details>;
}
