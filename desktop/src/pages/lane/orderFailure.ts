import type { Language } from "../../i18n";

type Row = Record<string, unknown>;
type Text = [string, string];

const localReasons: Record<string,Text> = {
 STOP_CLOSED:["停机指令已阻止发送","A stop blocked the order"],
 DECISION_IDENTITY_CONFLICT:["同一决策编号的内容不一致","Conflicting instructions for the same decision ID"],
 DEADLINE_EXPIRED:["订单在发送前已超时","Order expired before sending"],
 RISK_RESTRICTED:["发送前未通过风控检查","Risk check blocked the order before sending"],
 STRATEGY_AUTHORIZATION_EXPIRED:["策略授权已过期","Strategy authorization expired"],
 STALE_AUTH_GENERATION:["下单授权版本已变更","Order authorization changed"],
 RATE_LIMITED:["已达到发送频率上限","Order send rate limit reached"],
 MODE_MISMATCH:["订单与网关的交易模式不一致","Order and gateway modes differ"],
 DUPLICATE_CLAIM:["此订单已被接收处理，已阻止重复发送","Duplicate order dispatch blocked"],
 MARKET_NOT_WRITTEN:["模拟交易端尚未收到对应盘口","Simulator has not received the required order book"],
 INTERVAL_BOOK_INVALIDATED:["区间盘口已失效","Interval order book is no longer valid"],
 RECONCILIATION_CAPACITY_EXHAUSTED:["待核对订单数量已达上限","Pending order reconciliation limit reached"],
 TRANSPORT_TIMEOUT_BEFORE_PREFIX:["写入订单前连接超时","Connection timed out before writing the order"],
 TRANSPORT_PERMISSION_BEFORE_PREFIX:["写入订单前权限检查未通过","Permission denied before writing the order"],
 TRANSPORT_VALIDATION_BEFORE_PREFIX:["写入订单前参数校验未通过","Validation failed before writing the order"],
 EXCHANGE_ALLOWANCE_INSUFFICIENT:["交易所授权额度不足，请在钱包中核对该资产的授权","Exchange allowance is insufficient. Check the asset approval in your wallet."],
 ADAPTER_ALLOWANCE_INSUFFICIENT:["适配器授权额度不足，请在钱包中核对该资产的授权","Adapter allowance is insufficient. Check the asset approval in your wallet."],
 ALLOWANCE_POLICY_UNMET:["授权额度未满足当前规则，请核对账户的授权要求","Allowance does not meet the current rules. Check the account’s approval requirements."],
 OUTCOME_OPERATOR_NOT_APPROVED:["未授权转移结果代币，请在钱包中核对操作权限","Outcome token transfers are not approved. Check operator permissions in your wallet."],
 TRANSPORT_ZERO_PREFIX:["发送通道未写入任何订单数据","Transport wrote no order data"],
 WRITER_QUEUE_FULL:["发送队列已满","Order queue is full"],
 WRITER_CHANNEL_CLOSED:["发送通道已关闭","Order channel closed"],
 SEALED_BEFORE_HANDOFF:["订单在交给网关前已被拦截","Order blocked before gateway handoff"],

 AUTHORITY_INVALIDATED:["发送权限已失效","Send permission is no longer valid"],
 CAPITAL_USDM_WALLET_BINDING:["无法核实合约钱包绑定","Futures wallet binding could not be verified"],
 PROTECTION_HELD_BEFORE_HANDOFF:["账户保护已拦截此单","Account protection blocked this order"],
 EXIT_INVALIDATED_BEFORE_DISPATCH:["退场条件已变化","Exit conditions changed"],
 WORKER_LEASE_INVALIDATED:["策略进程发送权限已失效","Strategy worker send permission expired or was revoked"],
 ORDER_BINDING_INVALIDATED:["订单绑定已失效","Order binding is no longer valid"],
 PLACEMENT_REVIEW_INVALIDATED:["下单复核结果已失效","Placement review is no longer valid"],
 RECOVERY_SHARED_CONFLICT:["共享风险核对存在冲突","Shared exposure could not be reconciled"],
 CLAIM_FIFO_PREDECESSOR_UNRESOLVED:["先前订单的库存归属尚未核实","Earlier inventory claim remains unresolved"],
 RETAINED_ORDER_HOLD_UNVERIFIED:["未能核实历史订单预留","Earlier order hold could not be verified"],
 JOURNAL_ADMISSION_BLOCKED:["交易日志暂不接受新委托","Trading journal is not accepting orders"],
 RECOVERY_REVIEW_REQUIRED:["恢复后的订单核对尚未完成","Recovery review pending"],
 REDUCTION_NOT_PROVEN:["无法确认本单只会减仓","Position reduction could not be verified"],
 JOURNAL_INTEGRITY_FAULT:["交易日志完整性校验未通过","Trading journal integrity check failed"],
 HISTORICAL_FINANCIAL_INPUT_PENDING:["历史资金变动尚未入账","Historical financial updates are pending"],
 VENUE_REPORTS_PENDING:["交易所回报尚未处理完成","Venue reports are pending"],
 CLIENT_RANGE_UNAVAILABLE:["无可用订单号段","No order ID range available"],
 STOP_EFFECTIVE:["停机指令已生效","Stop is in effect"],
 POSITION_LIMIT:["超过持仓上限","Position limit exceeded"],
 POSITION_LIMIT_UNPROVEN:["无法核实剩余持仓额度","Remaining position capacity could not be verified"],
 POSITION_LIMIT_RECONFIRM_REQUIRED:["持仓限额需重新核实","Position limit needs rechecking"],
 FEE_LIMIT:["费率超过委托上限","Fee exceeds the approved cap"],
 POLICY_VERSION_CHANGED:["交易规则版本已变更","Trading policy changed"],
 PERSONAL_PAYMENT_CAP_REQUIRED:["缺少支付上限","Payment cap required"],
 PERSONAL_BOOK_UNAVAILABLE:["手动交易分账不可用","Manual trading book unavailable"],
 MARKET_REFERENCE_REQUIRED:["缺少参考价格","Reference price required"],
 SEND_WINDOW_EXPIRED:["发送时限已过","Send window expired"],
};

function guidance(category: string): Text | undefined {
 switch (category) {
  // The existing localized allowance messages already contain instructions.
  case "EXCHANGE_ALLOWANCE_INSUFFICIENT": case "ADAPTER_ALLOWANCE_INSUFFICIENT":
  case "ALLOWANCE_POLICY_UNMET": case "OUTCOME_OPERATOR_NOT_APPROVED": return;
  case "STOP_CLOSED": case "STOP_EFFECTIVE": case "PROTECTION_HELD_BEFORE_HANDOFF":
   return ["请核对停机和账户保护状态。","Check stop and account protection status."];
  case "EXPIRED_BEFORE_DISPATCH": case "DEADLINE_EXPIRED": case "SEND_WINDOW_EXPIRED": case "INVALID_EXPIRATION":
   return ["请核对委托截止时间和本机时钟。","Check the order deadline and local clock."];
  case "STRATEGY_AUTHORIZATION_EXPIRED": case "STALE_AUTH_GENERATION": case "AUTHORITY_INVALIDATED":
  case "WORKER_LEASE_INVALIDATED": case "ORDER_BINDING_INVALIDATED": case "EXIT_INVALIDATED_BEFORE_DISPATCH":
   return ["请核对原合同、授权和策略运行状态。","Check the original contract, authorization and strategy status."];
  case "RISK_RESTRICTED": case "RISK_LIMIT": case "POSITION_LIMIT": case "POSITION_LIMIT_UNPROVEN":
  case "POSITION_LIMIT_RECONFIRM_REQUIRED": case "PLACEMENT_REVIEW_INVALIDATED":
   return ["请核对持仓、在途委托和风控限额。","Check positions, pending orders and risk limits."];
  case "BALANCE_OR_ALLOWANCE": return ["请同时核对可用余额和钱包授权额度。","Check both the available balance and wallet allowance."];
  case "CREDENTIAL_OR_PERMISSION": case "INVALID_SIGNATURE": case "TRANSPORT_PERMISSION_BEFORE_PREFIX":
   return ["请核对账户绑定和交易权限。","Check the account binding and trading permissions."];
  case "INSUFFICIENT_FUNDS": case "INSUFFICIENT_BALANCE": case "INSUFFICIENT_MARGIN":
  case "INSUFFICIENT_INVENTORY": case "INSUFFICIENT_FEE_ASSET": case "FEE_LIMIT": case "RETAINED_ORDER_HOLD_UNVERIFIED":
   return ["请核对可用余额、库存、预留和手续费。","Check available balances, inventory, holds and fees."];
  case "RATE_LIMITED": case "WRITER_QUEUE_FULL": case "SERVICE_BACKPRESSURE":
   return ["请核对发送频率和排队中的委托。","Check the send rate and queued orders."];
  case "WRITER_CHANNEL_CLOSED": case "TRANSPORT_ZERO_PREFIX": case "TRANSPORT_TIMEOUT_BEFORE_PREFIX":
  case "SERVICE_UNAVAILABLE": case "GATEWAY_DISCONNECTED":
   return ["请检查本机服务和网关连接。","Check the local service and gateway connection."];
  case "DUPLICATE_CLAIM": case "DECISION_IDENTITY_CONFLICT":
   return ["请核对原委托，请勿重复提交。","Check the original order. Do not resubmit."];
  default: return ["请按编号核对原委托条款和交易记录。","Use the ID to check the original terms and trading records."];
 }
}

// The enclosing record determines the outcome. A stale diagnostic cannot
// turn UNKNOWN, a cancellation or a pending request into a placement refusal.
export function refusal(row: Row, language: Language, label: (key: string, lang: Language) => string,
                        admission = false) {
 const unsent = !admission && row.state === "PROVEN_NOT_SENT";
 if (!unsent && row.state !== "REJECTED" && !(admission && row.state === "EXPIRED")) return;
 const failure = row.failure as Row | undefined;
 const local = unsent || admission;
 const index = language === "zh" ? 0 : 1;
 const source = failure?.source;
 const stage = failure?.stage;
 const valid = local ? source === "local" && (admission ? stage === "ADMISSION" :
     stage == null || stage === "SERVICE_BEFORE_HANDOFF" || stage === "GATEWAY_BEFORE_WRITE")
   : (source === "polymarket" || source === "binance") && (stage == null || stage === "VENUE")
     && (row.venue == null || row.venue === source);
 const phase = admission ? ["下单审核","Admission"] :
   !valid ? (unsent ? ["本地","Local"] : ["拒绝来源未确认","Rejection source unavailable"]) :
   stage === "SERVICE_BEFORE_HANDOFF" ? ["服务交付网关前","Service before gateway handoff"] :
   stage === "GATEWAY_BEFORE_WRITE" ? ["网关首次写入前","Gateway before first write"] :
   unsent ? ["本地","Local"] : ["交易所回报","Venue response"];
 const raw = valid ? failure?.category : undefined;
 const category = typeof raw === "string" && /^[A-Z0-9_]{1,96}$/.test(raw)
   && !["UNKNOWN", "UNCLASSIFIED"].includes(raw) ? raw : undefined;
 const message = category && local && Object.hasOwn(localReasons,category) ? localReasons[category][index] :
   category && (!unsent || stage != null) ? label(category,language) : ["原因未确认","Reason unavailable"][index];
 const code = valid && !local && typeof failure?.code === "string" && /^-?\d{1,10}$/.test(failure.code)
   ? (source === "polymarket" ? "HTTP " : "") + failure.code : undefined;
 const heading = [phase[index], valid && !local && source, code, message].filter(Boolean).join(" · ");
 return { heading, advice: guidance(category ?? "")?.[index], category };
}
