import type { PersonalAccountStatus } from "../api";
import type { Language } from "../i18n";
import { independentReviewAvailable, isolatedOrders, missingEvidenceLabel, sharedHistoryConflict } from "../personalAccounts";

const reasons = new Map<string, [string, string]>([
  ["ORDER_LOOKUP_NO_ID", ["交易所回复中缺少有效的订单编号，无法判断是否成交。", "The exchange returned no usable order ID. Execution remains unconfirmed."]],
  ["ORDER_LOOKUP_NOT_FOUND", ["交易所暂未查到原订单，仍需核对成交记录。", "The exchange could not find the order. Its fills still need checking."]],
  ["ORDER_LOOKUP_PAGING_UNVERIFIED", ["交易所返回的记录不完整或重复。", "Exchange records are incomplete or duplicated."]],
  ["ORDER_LOOKUP_IDENTITY_CONFLICT", ["订单信息与原始记录不一致。", "Order details disagree with the original record."]],
  ["ORDER_LOOKUP_AUTH", ["订单查询认证失败，请核对签名账户和凭据。", "The order query failed authentication. Check the signing account and credentials."]],
  ["ORDER_LOOKUP_DENIED", ["交易所拒绝访问订单记录，请核对访问权限。", "The exchange denied access to order records. Check permissions."]],
  ["ORDER_LOOKUP_RATE_LIMIT", ["交易所限制了查询频率，请稍后查看。", "The exchange rate limited order queries. Check again later."]],
  ["ORDER_HISTORY_UNVERIFIED", ["尚未取得完整的订单和成交记录。", "Order and fill history could not be verified."]],
]);

const sharedDependencies = new Map<string, [string, string]>([
  ["RECOVERY_SHARED_CONFLICT", ["共享账户记录冲突，请核对成交和预占。","Check conflicting shared fills and holds."]],
  ["JOURNAL_INTEGRITY_FAULT", ["账本完整性异常，请核对日志。","Check journal integrity."]],
  ["HISTORICAL_FINANCIAL_INPUT_PENDING", ["历史资金记录待读取。","Historical financial records pending."]],
  ["STOP_EFFECTIVE", ["停止仍生效。","STOP is active."]],
  ["VENUE_REPORTS_PENDING", ["交易场所回报待处理。","Venue reports pending."]],
  ["GATEWAY_DISCONNECTED", ["交易网关已断开，请检查连接。","Check the disconnected gateway."]],
  ["SERVICE_BACKPRESSURE", ["服务正在处理积压请求，请稍后重试。","Service backlog. Try later."]],
  ["CLIENT_RANGE_UNAVAILABLE", ["订单号段尚未核实。","Order ID range unverified."]],
  ["PENDING_ORDER_INSTALL", ["订单登记尚未完成。","Order registration pending."]],
  ["PREDICTION_REDEMPTION_PENDING", ["预测市场赎回待核对。","Prediction redemption pending."]],
  ["EXTERNAL_ORDER_RECONCILIATION_REQUIRED", ["外部订单责任待核对。","External order reconciliation required."]],
  ["FILL_RECONCILIATION_REQUIRED", ["成交或费用待核对。","Reconcile fills and fees."]],
  ["ORDER_DISCREPANCY_UNRESOLVED", ["订单差异尚未核清。","Order discrepancy unresolved."]],
  ["ACCOUNT_OBSERVATION_UNRESOLVED", ["请刷新账户并核对余额及持仓。","Refresh the account and verify balances and positions."]],
  ["SETTLEMENT_EVIDENCE_REQUIRED", ["缺少共享资金或结算证据。","Shared funds or settlement evidence required."]],
]);

const retryReasons = new Map<string, [string, string]>([
  ["EXTERNAL_WALLET_FILL_UNRESOLVED", ["钱包成交归属未核实，请核对成交和费用。", "Check the ownership and fees of unattributed wallet fills."]],
  ["HISTORY_IDENTITY_CONFLICT", ["历史标识不一致，请核对原订单和成交记录。","Compare the original order and fill identities."]],
  ["HISTORY_ID_COLLISION", ["历史编号重复，请核对原始记录的归属。","Check ownership of duplicate historical IDs."]],
  ["HISTORY_FEE_DENOMINATION", ["费用币种未核实，请核对成交费用明细。","Verify the fee currency in the fill record."]],
  ["HISTORY_PRICE_MISMATCH", ["价格不一致，请比对原订单与成交价格。","Compare the original order and fill prices."]],
  ["HISTORY_AMOUNT_INVALID", ["金额或数量无效，请核对原始成交。","Verify the invalid amount or quantity against the original fill."]],
  ["HISTORY_POSITION_INVALID", ["链上成交顺序无效，请核对原始回执。","Check execution order against the original receipt."]],
  ["HISTORY_CAPACITY", ["历史记录超过核对上限，请联系维护者。","History exceeds the review limit. Contact support."]],
  ["HISTORY_RECEIPT_MISSING", ["缺少成交回执，请核对原始凭证。","A fill receipt is missing. Check the original evidence."]],
  ["HISTORY_AMOUNT_CONFLICT", ["成交金额不一致，请比对账本与回执。","Compare conflicting fill amounts in the ledger and receipt."]],
  ["HISTORY_POSITION_CONFLICT", ["成交顺序不一致，请核对链上回执。","Check conflicting execution positions against chain receipts."]],
  ["TRADE_PAGES_INCOMPLETE", ["成交分页不完整，请检查查询权限及连接。","Trade pages are incomplete. Check access and connectivity."]],
  ["WALLET_CAPACITY", ["钱包记录超过核对上限，请联系维护者。","Wallet data exceeds the review limit. Contact support."]],
  ["ORDER_HOLDS_UNVERIFIED", ["旧单标识或预占记录与账本不一致。请核对原请求和预占。", "Check the original request and its reservation against the ledger."]],
  ["ACCOUNT_RESOURCES_UNVERIFIED", ["当前余额、库存或保证金未核实。请刷新账号连接状态。", "Refresh the account to verify current funds, inventory or margin."]],
  ["REVIEW_BINDING_CHANGED", ["核对期间账本、授权或行情已变化，需重新核对。", "The ledger, authority or observation changed during review."]],
  ["REVIEW_WORKER_FAILED", ["后台核对任务中断，将重新尝试。", "The background review was interrupted and will retry."]],
  ["REVIEW_SOURCE_UNAVAILABLE", ["尚未连接到原账户的核对接口。请检查连接。", "Check the original account connection."]],
  ["FUNDING_INVENTORY_UNVERIFIED", ["未能核对资金钱包与交易所的余额和持仓。请检查两端连接和数据。", "Check wallet and exchange connectivity, balances and positions."]],
  ["ORDER_BINDING_UNVERIFIED", ["旧单身份或已入账成交无法与原记录匹配，请核对订单明细。", "Check the original order identity and booked fills."]],
  ["WALLET_OPEN_INVENTORY_UNVERIFIED", ["钱包挂单未能核实，请核对交易所当前挂单。", "Verify the open orders for this wallet."]],
  ["WALLET_TRADES_UNVERIFIED", ["钱包成交列表读取不完整，请检查成交查询权限与连接。", "Check trade history permissions and connectivity."]],
  ["WALLET_LOGS_UNVERIFIED", ["链上成交记录未核实，请检查节点的历史查询能力。", "Verify the node can read historical execution logs."]],
  ["WALLET_EXECUTION_CONFLICT", ["发现未入账或不一致的成交，请核对成交和费用。", "Reconcile unbooked or conflicting fills and fees."]],
  ["WALLET_FILL_HISTORY_UNVERIFIED", ["钱包成交历史仍未核实，请核对成交记录。", "Verify the wallet execution history."]],
]);

type Review = NonNullable<NonNullable<PersonalAccountStatus["service_control"]>["order_isolation"]>;
const stageLabels = new Map<string, [string, string]>([
  ["LOCAL_HISTORY", ["本机成交历史","Local fill history"]],
  ["ORDER_BINDING", ["订单身份核对","Order identity"]],
  ["OPEN_INVENTORY", ["挂单与资金核对","Open orders and funds"]],
  ["TRADE_PAGES", ["逐页读取成交","Trade history pages"]],
  ["CHAIN_RECEIPTS", ["链上回执核对","Chain receipts"]],
  ["FINAL_REVALIDATION", ["最终复核","Final revalidation"]],
]);
const scopeLabels = new Map<string, [string, string]>([
  ["ORDER", ["单笔订单","One order"]],
  ["POSITION", ["相关持仓","Affected position"]],
  ["ACCOUNT", ["共享账户","Shared account"]],
  ["HISTORY", ["历史记录","Historical records"]],
]);
export function reviewReason(code: string | undefined, lang: "zh" | "en") {
  return retryReasons.get(code ?? "")?.[lang === "zh" ? 0 : 1];
}

const fieldLabels = new Map<string, [string, string]>([
  ["venue_order_id", ["交易所订单号","venue order id"]],
  ["native_trade_id", ["成交编号","native trade id"]],
  ["fee_asset", ["费用币种","fee asset"]],
  ["price", ["价格","price"]],
  ["qty", ["数量","qty"]],
  ["fee", ["费用","fee"]],
  ["gross_quote", ["成交总额","gross quote"]],
  ["claim_position", ["链上成交顺序","claim position"]],
  ["fills", ["成交记录","fills"]],
  ["orders", ["订单记录","orders"]],
  ["order_status", ["订单状态","order status"]],
  ["order_holds", ["订单预占","order holds"]],
  ["funding_inventory", ["资金与库存","funding inventory"]],
  ["open_orders", ["挂单","open orders"]],
  ["trades", ["成交列表","trades"]],
  ["next_cursor", ["分页游标","next cursor"]],
  ["receipts", ["回执","receipts"]],
  ["chain_logs", ["链上日志","chain logs"]],
  ["evidence", ["核对证据","evidence"]],
  ["worker", ["后台任务","worker"]],
  ["intent", ["原始请求","intent"]],
  ["instrument", ["交易标的","instrument"]],
  ["side", ["买卖方向","side"]],
  ["transactions", ["交易记录","transactions"]],
  ["pages", ["分页记录","pages"]],
]);

function ReviewChanges({ before, current, zh }: { before: Review; current: Review; zh: boolean }) {
  const changes: string[] = [];
  for (const [key, label] of [
    ["held_count", zh ? "预留订单" : "Held orders"],
    ["legacy_missing_position", zh ? "缺少链上顺序" : "Missing execution order"],
    ["legacy_missing_gross", zh ? "缺少成交总额" : "Missing gross amount"],
  ] as const) {
    if (before[key] != null && current[key] != null && before[key] !== current[key]) {
      changes.push(label + " " + before[key] + " → " + current[key]);
    }
  }
  if (current.last_result === "CHECKING") return null;
  if ((["stage", "scope", "field", "local_ref", "last_failure", "last_result", "history_status", "history_shared_conflict", "shared_dependency"] as const).some(key =>
    before[key] !== current[key])) {
    changes.push(zh ? "核对状态有变化，详见下方" : "Review status changed. See below.");
  }
  return <p>{zh ? "与刷新前相比 · " : "Since refresh · "}{changes.join(" · ") ||
    (zh ? "尚未观察到预留或核对结果变化。" : "No change observed in holds or review findings yet.")}</p>;
}

function HistoryReview({ review, zh }: { review: Review; zh: boolean }) {
  const state = review.history_shared_conflict ? "CONFLICT" : review.history_status;
  if (!state) return null;
  const seconds = Math.ceil((review.history_retry_after_ms ?? 0) / 1000);
  const text = {
    PENDING: zh ? "尚未完成" : "Pending",
    CHECKING: zh ? "正在核对" : "Checking",
    RETRY_PENDING: zh ? `未完成，约 ${seconds} 秒后自动重试` : `Incomplete. Automatic retry in about ${seconds} seconds`,
    AWAITING_EVIDENCE: zh ? "等待新证据" : "Waiting for new evidence",
    VERIFIED: zh ? "已核实" : "Verified",
    CONFLICT: review.history_shared_conflict === false && review.shared_dependency !== "RECOVERY_SHARED_CONFLICT"
      ? (zh ? "相关持仓的卖出或结算受限。其他订单按单核验。" : "Sales or settlement of the affected position are restricted. Other orders are checked individually.")
      : (zh ? "共享账户记录冲突，暂停新单。请核对成交与预占。" : "Shared account conflict. New orders blocked. Check fills and holds."),
  }[state];
  if (state === "CHECKING" && (review.held_count ?? 0) > 0) {
    const count = review.held_count;
    return <p>{zh ? count + " 笔历史订单正在后台核对，已保留相应资金或库存。"
      : count + (count === 1 ? " past order is" : " past orders are") + " being checked in the background. Funds or inventory remain reserved."}</p>;
  }
  return <p>{state === "RETRY_PENDING" && zh && !!review.held_count && review.held_count + " 笔历史订单仍待核对 · "}{zh ? "后台历史补查" : "Background history review"} · {text}
    {review.history_attempts != null && (zh ? `（已查 ${review.history_attempts} 次）` : ` (attempts: ${review.history_attempts})`)}</p>;
}

function LatestReview({ review, zh }: { review: Review; zh: boolean }) {
  const lang = zh ? 0 : 1;
  const stage = stageLabels.get(review.stage ?? "")?.[lang];
  const scope = scopeLabels.get(review.scope ?? "")?.[lang];
  const field = fieldLabels.get(review.field ?? "")?.[lang];
  const reason = retryReasons.get(review.last_failure ?? "")?.[lang];
  const ref = /^(?:order-[0-9]{1,10}(?:\/fill-[0-9]{1,10})?|fill-[0-9]{1,10})$/.test(review.local_ref ?? "") ? review.local_ref : undefined;
  const history = review.history_shared_conflict || review.history_status === "CONFLICT"
    || (!!review.history_status && ["RESERVES_RETAINED", "RECONCILED"].includes(review.last_result ?? ""));
  const blocked = review.last_result === "AWAITING_EVIDENCE" || review.history_status === "AWAITING_EVIDENCE" || (!!reason && review.retryable === false);
  return <>
    {(stage || reason || blocked) && <>
      <strong>{history ? (zh ? "上次历史补查未通过" : "Last history check failed")
        : (zh ? "最近一次核对未通过" : "Latest check failed")}{stage && " · " + stage}</strong>
      <p>{[scope && (zh ? "影响范围：" : "Scope: ") + scope,
        field && (zh ? "字段：" : "Field: ") + field, ref].filter(Boolean).join(" · ")}</p>
      {reason && <p>{reason}</p>}
      {blocked && <p>{zh ? "等待新证据。相同记录不会自动重试。核对原始记录后，可刷新账号连接状态重新检查。"
        : "Waiting for new evidence. Unchanged records will not retry automatically. Check the originals, then refresh the account connection."}</p>}
    </>}
    {!!(review.legacy_missing_position || review.legacy_missing_gross) && <p>{zh
      ? "历史成交缺少可选字段：" : "Optional fields missing from historical fills: "}
      {[review.legacy_missing_position && (zh ? "链上成交顺序 " : "execution order ") + review.legacy_missing_position,
        review.legacy_missing_gross && (zh ? "成交总额 " : "gross amount ") + review.legacy_missing_gross].filter(Boolean).join(" · ")}
      {zh ? "。仅缺少这些字段不代表成交冲突。" : ". These omissions alone do not indicate a conflict."}</p>}
  </>;
}

export function showServiceCheck(account: PersonalAccountStatus) {
  return ["control_unavailable", "offline", "needs_review", "sync_unverified"].includes(account.service_status)
    || isolatedOrders(account) || !!account.service_control?.order_isolation?.retrying;
}

function ReviewStatus({ account, language, before }: { account: PersonalAccountStatus; language: Language; before?: Review }) {
  const zh = language === "zh";
  const control = account.service_control;
  const pending = account.service_status === "needs_review" || sharedHistoryConflict(account);
  const isolation = control?.order_isolation;
  const held = isolation?.held_count ?? 0;
  const review = pending || held > 0 ? control?.order_review : undefined;
  const resume = !pending && account.allowed_actions?.includes("resume");
  const unknown = review?.unknown_count ?? 0;
  const conflicts = review?.conflict_count ?? 0;
  const automatic = isolation?.retrying === true && isolation.last_result !== "AWAITING_EVIDENCE";
  const failure = retryReasons.get(isolation?.last_failure ?? "")?.[zh ? 0 : 1];
  const dependency = sharedDependencies.get(isolation?.shared_dependency ?? "")?.[zh ? 0 : 1];
  const waiting = (isolation?.retry_after_ms ?? 0) > 0;
  if (!pending && !isolatedOrders(account) && !automatic && !held && !failure && !before
    && !isolation?.history_status && !isolation?.legacy_missing_position && !isolation?.legacy_missing_gross
    && !(resume && isolation?.last_result === "RECONCILED")) return null;
  const details = pending || isolatedOrders(account) ? missingEvidenceLabel(account.missing_evidence, language, account.recovery_conflicts) : "";
  const message = [...new Set(review?.reasons)].map(key => reasons.get(key)?.[zh ? 0 : 1]).filter(Boolean).join(zh ? "" : " ");
  const cadence = waiting && automatic
    ? Math.ceil((isolation?.retry_after_ms ?? 0) / 1000) : 0;
  return <div className="order-recovery small" role="status">
    {control?.active_stop === "MAINTENANCE" && <strong>{zh ? "维护停止仍生效。核对旧单不会恢复交易。" : "Maintenance stop active. Reviewing old orders cannot resume trading."}</strong>}
    {control?.active_stop === "EMERGENCY" && <strong>{zh ? "紧急停止仍生效。普通恢复不会解除停止。" : "Emergency stop active. Ordinary recovery cannot clear it."}</strong>}
    {(unknown > 0 || conflicts > 0) && <p>{zh ? "本次启动时发现以下问题" : "At service startup"}</p>}
    {unknown > 0 && <strong>{zh ? unknown + " 笔历史订单结果待核实" : "Unconfirmed past orders · " + unknown}</strong>}
    {conflicts > 0 && <strong>{zh ? conflicts + " 笔订单记录存在冲突" : "Conflicting order records · " + conflicts}</strong>}
    {message && <p>{message}</p>}
    {details && <p>{(failure || isolation?.history_status) && (zh ? "启动时记录 · " : "At startup · ")}{details}</p>}
    {isolatedOrders(account) && !isolation?.history_status && !account.missing_evidence?.includes("EXTERNAL_ACCOUNT_WITNESS_REQUIRED") && <p>{zh ? "尚未核清整个账户的历史记录。" : "Full account history remains unverified."}</p>}
    {before && isolation && <ReviewChanges before={before} current={isolation} zh={zh} />}
    {isolation && <HistoryReview review={isolation} zh={zh} />}
    {isolation && <LatestReview review={isolation} zh={zh} />}
    {!sharedHistoryConflict(account) && isolation?.last_result === "RECONCILED" && <p>{zh ? "旧单核对已通过。" : "Order reconciliation completed."}</p>}
    {held > 0 && (isolation?.history_status !== "CHECKING" || isolation.history_shared_conflict) && <p>{zh ? "已为 " + held + " 笔订单保留所需资金或库存。" : "Funds or inventory remain reserved for " + held + (held === 1 ? " order." : " orders.")}</p>}
    {dependency && <p>{zh ? "当前限制 · " : "Current restriction · "}{dependency}</p>}
    {!dependency && isolation?.last_result === "SHARED_PROOF_REQUIRED" && <p>{zh ? "共享资金或库存还未核清，暂时无法确认哪些新单可用。" : "Shared funds or inventory remain unverified. Independent spending is unconfirmed."}</p>}
    {!failure && isolation?.last_result === "EVIDENCE_CHANGED" && <p>{zh ? "核对期间账户或账本发生变化，原结果已失效。" : "The account or ledger changed during the check. Earlier results no longer apply."}</p>}
    {automatic && <p>{cadence
      ? (zh ? "后台将在约 " + cadence + " 秒后重新核对。" : "The next background check is in about " + cadence + " seconds.")
      : (zh ? "后台正在重新核对。" : "The background check is in progress.")}</p>}
    {pending && <p>{zh ? "手动下单尚未恢复。请在「我的订单」核对原请求，勿重复提交。"
      : "Manual orders are unavailable pending reconciliation. Check My orders. Do not resubmit the original request."}</p>}
    {resume && <p>{zh ? "手动下单仍处于停止状态。确认恢复后才能审核新单，旧单不会自动重发。"
      : "Manual orders remain stopped. Resume the service to review new orders. Old orders are not resubmitted."}</p>}
    {!pending && !resume && (isolatedOrders(account) || held > 0) && <p>{independentReviewAvailable(account)
      ? (zh ? "新订单会单独核验，请勿重复提交旧单。"
        : "New manual orders are reviewed individually. Funds, inventory and risk must be independent. Checks repeat before sending. Do not resubmit old orders.")
      : (zh ? "预留资金不代表已获交易许可。请先核对上方的服务和授权状态，勿重发旧单。"
        : "Reservations do not authorize trading. Check the service and permission status above. Do not resubmit old orders.")}</p>}
  </div>;
}

// The recovery proof describes the original restore. Current account sync
// and Reader presence are independent observations, never permission to send.
export function AccountRecovery({ account, language, before }: {
  before?: Review;
  account?: PersonalAccountStatus;
  language: Language;
}) {
  const control = account?.service_control;
  if (!account || account.service_status === "control_unavailable") return null;
  const proof = control?.recovery_proof;
  const limited = control?.recovery_basis === "PERSONAL_LIABILITY_ONLY";
  const status = <ReviewStatus account={account} language={language} before={before} />;
  if (!control || (!limited && !isolatedOrders(account) && !control.order_isolation
    && (!proof || (account.service_status !== "needs_review" && (control.restore_epoch ?? 0) < 2)))) return status;

  const t = (zh: string, en: string) => language === "zh" ? zh : en;
  const result = (value: unknown) => value === true ? t("已核实", "Verified")
    : value === false ? t("未核实", "Unverified") : t("未报告", "Unavailable");
  const reader = account.market_data_disconnected;
  return <>{status}<details className="small account-recovery">
    <summary>{limited ? t("恢复范围仅限本机已知订单", "Recovery covers locally known orders only")
      : t("查看账户恢复明细", "Account recovery details")}</summary>
    <dl>
      <dt>{t("恢复时的本机订单", "Locally known orders at recovery")}</dt>
      <dd>{result(proof?.local_order_coverage)}</dd>
      <dt>{t("整户历史账目", "Account history")}</dt>
      <dd>{result(proof?.account_history)}</dd>
      <dt>{t("交易场所全部订单的归属", "Coverage of all venue orders")}</dt>
      <dd>{result(proof?.reverse_inventory)}</dd>
      {control.order_isolation?.attempts != null && <>
        <dt>{t("后台核对次数", "Background checks")}</dt>
        <dd>{control.order_isolation.attempts}</dd>
      </>}
      <dt>{t("当前账户同步", "Current account sync")}</dt>
      <dd>{result(control.account_sync_ready)}</dd>
      <dt>{t("行情读取连接", "Market data reader")}</dt>
      <dd>{reader === true ? t("未连接", "Disconnected") : reader === false
        ? t("已连接", "Connected") : t("未报告", "Unavailable")}</dd>
    </dl>
    {control.current_resources_required === true &&
      <p>{t("下单时仍会自动核对当前余额和持仓。", "Current balances and positions are checked automatically at order time.")}</p>}
  </details></>;
}
