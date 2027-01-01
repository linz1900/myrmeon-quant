import { useQuery, useQueryClient } from "@tanstack/react-query";
import { personalAccountStop, type AccountStopEvidence, type PersonalAccountStatus } from "../api";
import type { Language } from "../i18n";
import { emergencyClosed, stopHistoryKey, type StopHistory } from "../personalAccounts";

type Props = { account?: PersonalAccountStatus; language: Language; unavailable: boolean };

export function AccountStop({ account, language, unavailable }: Props) {
  if (account?.environment !== "LIVE" || !account.stop_target || !account.stop_registration) return null;
  return <RegisteredStop account={account} language={language} unavailable={unavailable}
    target={account.stop_target} key={account.stop_registration} />;
}

function RegisteredStop({ account, target, language, unavailable }: Required<Props> & { target: string }) {
  const client = useQueryClient();
  const key = stopHistoryKey(account);
  const { data: history } = useQuery<StopHistory>({ queryKey: key, enabled: false, gcTime: Infinity });
  const t = (cn: string, en: string) => language === "zh" ? cn : en;
  const { request, known } = history ?? {};
  const latest = unavailable || request?.pending ? undefined : account.stop_observation;
  const current = latest && (!request || latest.observed_at_ms > request.at) ? latest : undefined;
  const active = emergencyClosed(current);
  const conflict = known && current && !active;
  const routine = !known && !request && current?.emergency === false &&
    current.service_closed === false && current.gateway_closed === false;

  async function stop() {
    if (client.getQueryData<StopHistory>(key)?.request?.pending) return;
    const id = crypto.randomUUID().replaceAll("-", "");
    client.setQueryData<StopHistory>(key, old => ({
      ...old, request: { id, pending: true, at: Date.now() },
    }));
    let receipt: AccountStopEvidence | undefined;
    try {
      const reply = await personalAccountStop(account.account_id, target, id);
      if (reply?.account_id === account.account_id && reply.registration === account.stop_registration
          && reply.command_id === id && reply.evidence?.command_id === id && emergencyClosed(reply.evidence)) {
        receipt = reply.evidence;
      }
    } catch {
      // A transport error cannot establish whether the gate closed.
    }
    client.setQueryData<StopHistory>(key, old => ({
      known: receipt ?? old?.known,
      request: { id, pending: false, at: Date.now(), receipt },
    }));
    // Read only. A lost acknowledgement must never cause an automatic repeat.
    await client.invalidateQueries({ queryKey: ["personal-accounts"] });
  }

  function evidence(item: AccountStopEvidence) {
    const closed = (flag: boolean | null) => flag === true ? t("已关闭", "closed")
      : flag === false ? t("未关闭", "open") : t("未确认", "unconfirmed");
    const stored = (flag: boolean | null) => flag === true ? t("已保存", "saved")
      : flag === false ? t("未保存", "unsaved") : t("未确认", "unconfirmed");
    return <span>
      {t("普通新单入口", "New order entry")} {closed(item.service_closed)} · {t("发送网关", "Send gateway")} {closed(item.gateway_closed)}
      {" · "}{t("本机撤权", "Local revocation")} {stored(item.local_revoked)}
      {" · "}{t("交易日志", "Journal")} {stored(item.journal_persisted)}
      {item.sequence && <> #{item.sequence}</>} · <span className="muted">{new Date(item.observed_at_ms).toLocaleString()}</span>
    </span>;
  }

  return <section aria-label={t("账户紧急停止", "Account emergency stop")} className="account-stop small">
    <div className="account-stop-action">
      <button type="button" className="danger" disabled={request?.pending} onClick={() => void stop()}>
        {t("紧急停止整个账户", "Emergency STOP")} · {account.account_id}
      </button>
      <span>{t("阻止全账户普通新单。不会撤单或平仓，挂单仍可能成交。",
        "Blocks new ordinary orders across this account. Existing orders may still fill. No cancellation or liquidation.")}</span>
    </div>
    <div role="status" className="account-stop-status">
      {routine ? <details>
        <summary>{t("最近一次停止状态核对", "Last stop status check")}</summary>
        {evidence(current)}
      </details> : <div>
        <strong>{request?.pending ? t("正在请求紧急停止…", "Requesting emergency stop…")
          : !current ? t("当前停止状态未确认。", "Current stop status unconfirmed.")
          : active ? t("紧急停止生效", "Emergency stop active") : t("最近查询", "Last check")}</strong>
        {current && <> · {evidence(current)}</>}
      </div>}
      {active && current.command_id && current.command_id !== request?.id &&
        <div>{t("生效的停止命令", "Effective STOP")} · <code className="muted">{current.command_id}</code></div>}
      {request && <div>{t("停止请求", "STOP request")} · <code className="muted">{request.id}</code>
        {!request.pending && !request.receipt && <> · {t("回执未确认", "Receipt unconfirmed")}</>}</div>}
      {request?.receipt && <div>{t("原回执", "Original receipt")} · {evidence(request.receipt)}</div>}
      {known && !active && known.observed_at_ms !== request?.receipt?.observed_at_ms && <div>
        {t("上次已确认紧急停止", "Last confirmed emergency stop")} · {evidence(known)}
      </div>}
    </div>
    {conflict && <p className="error" role="alert">{t("当前报告与此前的紧急停止冲突。请核对原服务。",
      "This report conflicts with an earlier emergency stop. Check the original service.")}</p>}
    {(!current || conflict || request || active) && <button type="button" className="ghost"
      onClick={() => void client.invalidateQueries({ queryKey: ["personal-accounts"] })}>
      {t("核对停止状态", "Check stop status")}
    </button>}
  </section>;
}
