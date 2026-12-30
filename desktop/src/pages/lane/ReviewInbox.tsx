import { useEffect, useState } from "react";
import type { PersonalAccountStatus } from "../../api";
import type { Language } from "../../i18n";
import { personalActivity } from "../../api";
import { useQuery } from "@tanstack/react-query";
import { activitySnapshot } from "./accountOrders";
import { sharedHistoryConflict } from "../../personalAccounts";
import { reviewReason } from "../AccountRecovery";

type Row = Record<string, unknown>;
type Item = { key: string; row: Row; id: string };

// Store only opaque task IDs locally. A deleted task leaves an ingestion
// watermark, never an order, a balance, an authorization or an acknowledgement.
async function taskKey(scope: string, row: Row, id: string) {
  const raw = JSON.stringify([scope, id, row.created_logical_ns ?? row.created_ns,
    row.filled_qty, row.reserved_cash, row.reserved_qty, row.fee]);
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(raw));
  return "review-v1:" + Array.from(new Uint8Array(bytes), v => v.toString(16).padStart(2, "0")).join("");
}

export function useReviews(rows: Row[], account: string, status?: PersonalAccountStatus) {
  const scope = JSON.stringify([account, status?.environment, status?.venue, status?.product]);
  const [items, setItems] = useState<Item[]>([]);
  const [failed, setFailed] = useState(false);
  const [confirm, setConfirm] = useState("");
  const pending = rows.filter(r => r.state === "UNKNOWN").map(row => ({
    row, id: String(row.id ?? row.logical_order_id ?? (row._request as Row)?.request_id ?? "")
  })).filter(r => r.id);
  // Projection follows the current verified page, never polling the venue.
  const signature = JSON.stringify(pending.map(({id,row}) => [id, row.instrument, row.created_logical_ns,
    row.created_ns, row.filled_qty, row.reserved_cash, row.reserved_qty, row.fee]));
  useEffect(() => {
    let alive = true;
    setConfirm("");
    setItems([]);
    void Promise.all(pending.map(async ({row, id}) => ({ key: await taskKey(scope, row, id), row, id })))
      .then(all => {
        if (!alive) return;
        const byId = new Map(all.map(i => [i.key, i]));
        const current = Array.from(byId.values());
        try {
          setItems(current.filter(({key}) => {
            if (localStorage.getItem(key + ":seen")) return false;
            if (!localStorage.getItem(key)) localStorage.setItem(key, "pending");
            return true;
          }));
        } catch { setFailed(true); setItems(current); }
      }).catch(() => { if (alive) setFailed(true); });
    return () => { alive = false; };
  }, [signature, scope]);
  function remove(key: string) {
    try {
      localStorage.setItem(key + ":seen", "1");
      localStorage.removeItem(key);
      setItems(old => old.filter(i => i.key !== key));
      setConfirm("");
    } catch { setFailed(true); }
  }
  return {items, confirm, setConfirm, remove, failed};
}

export function ReviewAction({row, reviews, status, language}: {
  row: Row; reviews: ReturnType<typeof useReviews>; status?: PersonalAccountStatus; language: Language;
}) {
  const tr = (a: string, b: string) => language === "zh" ? a : b;
  const {items, confirm, setConfirm, remove} = reviews;
  const id = String(row.id ?? row.logical_order_id ?? (row._request as Row)?.request_id ?? "");
  const key = items.find(i => i.id === id)?.key;
  if (!key) return null;
  const reason = reviewReason(status?.service_control?.order_isolation?.last_failure, language);
  return <div className="order-detail review-inbox">
    {reason && <p>{tr("账户核对结果 · ", "Account check · ")}{reason}</p>}
    <p>{sharedHistoryConflict(status)
      ? tr("共享资金存在冲突，涉及该资金的新单受限。", "A shared conflict restricts orders using these funds.")
      : tr("原单保留预占，新单单独核验。", "The original hold remains. New orders are checked separately.")}</p>
    {confirm === key ? <div className="toolbar">
      <span>{tr("删除本机待核对记录，不会撤销交易所订单。", "Deleting this local review does not cancel the venue order.")}</span>
      <button className="ghost" onClick={() => remove(key)}>{tr("确认删除", "Confirm deletion")}</button>
      <button className="ghost" onClick={() => setConfirm("")}>{tr("取消", "Cancel")}</button>
    </div> : <button className="ghost" onClick={() => setConfirm(key)}>{tr("删除", "Delete")}</button>}
  </div>;
}

export function RecoveryLink({status, language, open}: {
  status: PersonalAccountStatus; language: Language; open: () => void;
}) {
  const account = status.account_id;
  const control = status.service_control;
  const count = control?.order_isolation?.held_count ?? control?.order_review?.unknown_count ?? 0;
  const page = useQuery({
    queryKey: ["local-pending", account, status.credential_revision, control?.restore_epoch, count,
      status.local_read?.finished],
    enabled: count > 0, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
    queryFn: () => personalActivity(account, null, 25),
  });
  const {items} = useReviews(activitySnapshot(page.data, account).orders, account, status);
  const [visible, show] = useState(false);
  useEffect(() => {
    if (!items.length) { show(false); return; }
    try {
      if (!items.some(i => !localStorage.getItem(i.key + ":notified"))) return;
      items.forEach(i => localStorage.setItem(i.key + ":notified", "1"));
      show(true);
    } catch { show(true); }
  }, [items]);
  if (!visible || !count || !items.length) return null;
  return <div role="status" className="toolbar">
    <span>{language === "zh" ? "有历史订单尚未确认，请到「我的订单 → 待核对」查看。" : "Some orders are unresolved. See My orders → Unknown."}</span>
    <button className="ghost" onClick={() => {show(false); open();}}>{language === "zh" ? "去核对" : "Review orders"}</button>
  </div>;
}
