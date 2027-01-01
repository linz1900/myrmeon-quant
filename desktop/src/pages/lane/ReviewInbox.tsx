import { useEffect, useState } from "react";
import type { PersonalAccountStatus, PersonalActivity } from "../../api";
import type { Language } from "../../i18n";
import { personalActivity } from "../../api";
import { useQuery } from "@tanstack/react-query";
import { activitySnapshot, type ActivityCursor } from "./accountOrders";
import { sharedHistoryConflict } from "../../personalAccounts";
import { reviewReason } from "../AccountRecovery";

type Row = Record<string, unknown>;
type Item = { key: string; row: Row };
const reviewId = (row: Row) => row.id ?? row.logical_order_id ?? (row._request as Row)?.request_id;

// Store only opaque task IDs locally. A deleted task leaves an ingestion
// watermark, never an order, a balance, an authorization or an acknowledgement.
async function digest(fields: unknown[]) {
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(JSON.stringify(fields)));
  return Array.from(new Uint8Array(bytes), v => v.toString(16).padStart(2, "0")).join("");
}

async function reviewItem(scope: string, row: Row) {
  const identity = [scope, String(reviewId(row)), row.created_logical_ns ?? row.created_ns];
  const fills = Array.isArray(row.fills) ? row.fills.map(f =>
    JSON.stringify([f?.native_trade_id, f?.qty, f?.price, f?.fee, f?.fee_asset])).sort() : [];
  // Personal activity uses operator::order_view. History uses the state names.
  // Keep account revision, activity rank and observation times out of the key.
  const [legacy, current] = await Promise.all([
    digest([...identity, row.filled_qty, row.reserved_cash, row.reserved_qty, row.fee]),
    digest([...identity, row.filled ?? row.filled_qty, row.reserved_cash, row.reserved_qty,
      row.fees ?? row.fee, row.reserved_fee, row.released, row.liability,
      row.cancel_state ?? row.cancel_transport ?? (row.cancel_attempt ? "PENDING" : null),
      row.writer_started, row.handed_off, fills]),
  ]);
  return {legacy: "review-v1:" + legacy, key: "review-v2:" + current, row};
}

function migrateReview(legacy: string, key: string) {
  // v1 never recorded the extra facts. Use the first matching snapshot as
  // their baseline, consuming each flag once so it cannot hide later changes.
  for (const flag of [":seen", ":notified"]) {
    if (localStorage.getItem(legacy + flag)) {
      localStorage.setItem(key + flag, "1");
      localStorage.removeItem(legacy + flag);
    }
  }
  localStorage.removeItem(legacy);
}

// Resolve one account snapshot before applying device-only dismissals and
// paging the visible inbox. A Service scan may return an empty continuation.
// Discard interrupted snapshots, including the original rows and task keys.
async function readPending(account: string, signal: AbortSignal) {
  for (let attempt = 0; attempt < 2; attempt++) {
    let origin: ActivityCursor | undefined;
    let cursor: string | null = null;
    const visited = new Set<string>();
    const orders: Row[] = [];
    let incomplete = false;
    do {
      signal.throwIfAborted();
      const page: PersonalActivity = await personalActivity(account, cursor, 25, true);
      signal.throwIfAborted();
      const snapshot = activitySnapshot(page, account, origin);
      if (snapshot.changed) break;
      if (page.pending_only !== true || !page.revision || !page.scope?.writer_instance_id ||
          snapshot.orders.some(row => row.state !== "UNKNOWN" || !reviewId(row)) ||
          (page.reason === "MORE_REQUESTS" && !page.next_cursor) ||
          !page.scope.lane_id || page.scope.account !== account ||
          (!page.complete && !["SOME_REQUESTS_NEED_REVIEW", "MORE_REQUESTS",
            "ACCOUNT_RECONCILIATION_INCOMPLETE"].includes(page.reason ?? ""))) {
        throw Error("ACTIVITY_REPLY_INVALID");
      }
      origin ??= { revision: page.revision, scope: page.scope };
      incomplete ||= page.reason === "ACCOUNT_RECONCILIATION_INCOMPLETE";
      orders.push(...snapshot.orders);
      cursor = page.next_cursor ?? null;
      if (cursor === null) return {orders, incomplete, revision: page.revision};
      if (!cursor || visited.has(cursor)) throw Error("ACTIVITY_CURSOR_INVALID");
      visited.add(cursor);
    } while (cursor);
  }
  throw Error("REVISION_CHANGED");
}

export function usePendingActivity(account: string | null, status: PersonalAccountStatus | undefined, enabled: boolean) {
  const control = status?.service_control;
  return useQuery({
    queryKey: ["local-pending", account, status?.environment, status?.venue, status?.product,
      status?.credential_revision, control?.writer_instance_id, control?.restore_epoch,
      control?.order_isolation?.held_count, control?.order_review?.unknown_count, status?.local_read?.finished],
    enabled: enabled && !!account, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
    gcTime: 0,
    queryFn: ({signal}) => readPending(account!, signal),
  });
}

export function useReviews(rows: Row[] | undefined, account: string, status?: PersonalAccountStatus) {
  const scope = JSON.stringify([account, status?.environment, status?.venue, status?.product]);
  const [items, setItems] = useState<Item[]>([]);
  const [failed, setFailed] = useState(false);
  const [confirm, setConfirm] = useState("");
  const [loaded, setLoaded] = useState<{rows: Row[]; scope: string}>();
  useEffect(() => {
    let alive = true;
    setConfirm("");
    setFailed(false);
    setItems([]);
    setLoaded(undefined);
    if (!rows) return;
    void Promise.all(rows.map(row => reviewItem(scope, row)))
      .then(all => {
        if (!alive) return;
        const byId = new Map(all.map(i => [i.key, i]));
        const current = Array.from(byId.values());
        try {
          setItems(current.filter(({key, legacy}) => {
            migrateReview(legacy, key);
            if (localStorage.getItem(key + ":seen")) return false;
            if (!localStorage.getItem(key)) localStorage.setItem(key, "pending");
            return true;
          }));
        } catch { setFailed(true); setItems(current); }
      }).catch(() => { if (alive) setFailed(true); })
      .finally(() => { if (alive) setLoaded({scope, rows}); });
    return () => { alive = false; };
  }, [rows, scope]);
  function remove(key: string) {
    try {
      localStorage.setItem(key + ":seen", "1");
      localStorage.removeItem(key);
      setItems(old => old.filter(i => i.key !== key));
      setConfirm("");
    } catch { setFailed(true); }
  }
  const loading = !rows || loaded?.rows !== rows || loaded.scope !== scope;
  return {items: loading ? [] : items, confirm, setConfirm, remove, failed, loading};
}

export function ReviewAction({row, reviews, status, language}: {
  row: Row; reviews: ReturnType<typeof useReviews>; status?: PersonalAccountStatus; language: Language;
}) {
  const tr = (a: string, b: string) => language === "zh" ? a : b;
  const {items, confirm, setConfirm, remove} = reviews;
  const key = items.find(i => i.row === row)?.key;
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
  const count = Math.max(control?.order_isolation?.held_count ?? 0, control?.order_review?.unknown_count ?? 0);
  const page = usePendingActivity(account, status, count > 0);
  const {items} = useReviews(count && !page.isError && !page.isFetching ? page.data?.orders : undefined, account, status);
  const [visible, show] = useState(false);
  useEffect(() => {
    if (!items.length) { show(false); return; }
    try {
      if (!items.some(i => !localStorage.getItem(i.key + ":notified"))) return;
      items.forEach(i => localStorage.setItem(i.key + ":notified", "1"));
      show(true);
    } catch { show(true); }
  }, [items]);
  if (count && page.isError) return <div className="toolbar" role="alert">
    <span>{language === "zh" ? "暂时无法读取待核对订单。" : "Pending reviews unavailable."}</span>
    <button className="ghost" onClick={() => void page.refetch()}>{language === "zh" ? "重试" : "Retry"}</button>
  </div>;
  if (!visible || !count || !items.length) return null;
  return <div role="status" className="toolbar">
    <span>{language === "zh" ? "有历史订单尚未确认，请到「我的订单 → 待核对」查看。" : "Some orders are unresolved. See My orders → Unknown."}</span>
    <button className="ghost" onClick={() => {show(false); open();}}>{language === "zh" ? "去核对" : "Review orders"}</button>
  </div>;
}
