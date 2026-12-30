import { atoms } from "./fundingReturns";
import type { FundingBook, FundingInput, FundingReview, FundingView } from "../../fundingApi";

// A cash return and a holding return have different units. Match both
// sides of the reviewed movement before enabling the existing confirmation.
export function matchesPositionReview(input: FundingInput, book: FundingBook | undefined, review: FundingReview) {
  if (input.action !== "exit_position") return true;
  const {changes} = review;
  const quantity = atoms(input.quantity);
  const before = atoms(changes.available_before);
  const desk = atoms(changes.desk_before);
  return review.action === input.action && !!book?.exit_position &&
    changes.strategy_id === book.strategy_id && changes.allocation_id === input.allocation_id &&
    changes.instrument === input.instrument && changes.asset === input.asset &&
    changes.financial_revision === input.financial_revision &&
    quantity !== null && quantity > 0n && atoms(changes.quantity) === quantity &&
    before !== null && before === atoms(book.exit_position.available) && before >= quantity &&
    atoms(changes.available_after) === before - quantity && desk !== null && desk >= 0n &&
    atoms(changes.desk_after) === desk + quantity;
}

// An expiry-only request must never become a replacement if the grant changes during preview.
export function matchesDeadlineReview(input:FundingInput, grant:FundingView["grant"], review:FundingReview) {
  if (input.action !== "renew" || input.max_principal !== undefined) return true;
  const {changes} = review;
  return !!grant && grant.expires_at_ms != null && !grant.deadline_disabled && grant.expires_at_ms > Date.now() &&
    changes.grant_id === grant.grant_id && changes.grant_generation === grant.grant_generation &&
    changes.previous_expires_at_ms === String(grant.expires_at_ms) && changes.expires_at_ms === input.expires_at_ms &&
    changes.operation === (changes.expires_at_ms === changes.previous_expires_at_ms ? "UNCHANGED" : "EXTEND_GRANT");
}

// A financial revision can advance while the user reviews an unchanged grant.
// Only the bridge can classify the request and revalidate its terms on confirm.
export function renewalAllowsRevision(initial:FundingView["grant"], grant:FundingView["grant"], review?:FundingReview) {
  return !!initial && !!grant && !initial.expired && !grant.expired && !initial.revoked && !grant.revoked &&
    !!initial.grant_generation && initial.grant_generation === grant.grant_generation &&
    !initial.deadline_disabled && !grant.deadline_disabled && !!initial.principal_limit_disabled === !!grant.principal_limit_disabled &&
    initial.grant_id === grant.grant_id && initial.expires_at_ms === grant.expires_at_ms &&
    grant.expires_at_ms != null && grant.expires_at_ms > Date.now() &&
    (!review || (review.action === "renew" && ["UNCHANGED","EXTEND_GRANT"].includes(review.changes.operation)));
}

export function renewalText(review:FundingReview, zh:boolean) {
  const t = (cn:string,en:string) => zh ? cn : en;
  switch (review.changes.operation) {
    case "UNCHANGED": return {
      label:t("确认无变更","Confirm no changes"),
      impact:t("预算和期限未变。确认后不会发送命令或关闭合同。","Budget and expiry are unchanged. Confirmation sends no command and closes no contracts."),
      success:t("未发送命令。授权和合同均未变更。","No command sent. Grant and contracts unchanged."),
    };
    case "EXTEND_GRANT": return {
      label:t("确认延长授权","Confirm extension"),
      impact:t("仅延长本代授权，不关闭合同。服务确认新期限前，原授权期限仍然有效。各合同期限和 STOP 状态不变。","Only this grant’s expiry changes. The old deadline applies until the service confirms the new one. No contracts close. Individual deadlines and STOP remain unchanged."),
      success:t("已记录延长授权的同意，授权代次不变。各合同期限和 STOP 状态不变。请核对授权和合同是否仍有效。","Extension consent recorded for the same grant generation. Contract deadlines and STOP are unchanged. Check whether the grant and contracts are still active."),
    };
    default: return {
      label:t("确认换发授权","Confirm replacement"),
      impact:t("换发授权将关闭原合同。重新交易需另签合同。原挂单与成交仍按原分账核对。","Replacing the grant closes existing contracts. Trading requires new contracts. Existing orders and fills stay with their original books."),
      success:t("已记录换发授权，未划款。请核对原合同关闭状态，重新交易需另签合同。","Replacement recorded. No funds moved. Check contract closures. Trading requires new contracts."),
    };
  }
}

const captions: Record<string,string> = {
  target_quantity:"目标数量",fee_bps:"模拟费率",asset:"币种", fee:"费用", grant_id:"授权编号", grant_generation:"授权代次", expires_at_ms:"有效期至", previous_expires_at_ms:"原有效期至",
  max_cumulative_notional:"累计名义金额上限", max_principal:"投入上限",previous_max_principal:"原投入上限",committed:"已占额度（含历史亏损）", instruments:"市场", task_limits:"分组权限", group_budgets:"分组预算", strategies:"授权策略", rotations:"允许名单内调配",
  affected_strategies:"受影响策略", revoked:"撤销", task_id:"任务", strategy_id:"策略", allocation_id:"分账", allow_additional_principal:"允许追加",
  amount:"本次总额",principal_amount:"其中本金", maximum:"本次上限", limited_by:"限制来源", manual_before:"手动可用 · 原", manual_after:"手动可用 · 新",
  grant_before:"授权剩余 · 原", grant_after:"授权剩余 · 新", task_before:"任务剩余 · 原", task_after:"任务剩余 · 新",
  managed_before:"在管本金 · 原", managed_after:"在管本金 · 新", loss:"损失占额", surplus:"划拨前分账盈余",
  target_1:"目标一",target_2:"目标二",target_1_amount:"金额一",target_2_amount:"金额二",target_1_add:"目标一允许追加",target_2_add:"目标二允许追加",
  other_cash:"其中盈余", financial_revision:"资金版本", metric:"保护指标",before:"原阈值",value:"新阈值",reason:"原因",revision:"版本",
  immediate_trigger:"立即触发", approval_id:"审批编号", execution_id:"执行编号", contract_id:"合同编号",contract_kind:"合同类型",
  preflight_expires_at_ms:"预检到期",contract_expires_at_ms:"合同到期",market:"市场",kind:"类型",instrument:"交易标的",scope:"范围",strategy_version:"策略版本",check:"检查结果",
  stop:"紧急停止", sending:"发送权限", economic:"经济状态", environment:"环境", account_id:"账户",
};

export function FundingTime({ms}:{ms:number}) {
  const date = new Date(ms);
  return Number.isFinite(date.getTime()) ?
    <details><summary>{date.toLocaleString()}</summary>{date.toUTCString()}</details> : <>—</>;
}

export function FundingFormReview({review, zh}:{review:FundingReview;zh:boolean}) {
  function format(key:string, value:string): React.ReactNode {
    if (value === "OFF") {
      if (["expires_at_ms","previous_expires_at_ms"].includes(key)) return zh ? "授权不设期限" : "No grant deadline";
      if (["max_principal","previous_max_principal","grant_before","grant_after"].includes(key))
        return zh ? "总额上限已关闭" : "Total cap off";
    }
    if (key === "task_limits" || key === "strategies" || key === "group_budgets") {
      try {
        const entries = Object.entries(JSON.parse(value));
        return entries.map(([id,item]) => {
          const label = entries.length > 1 ? id + " · " : "";
          if (Array.isArray(item)) return <div key={id}>{label}{item.join(", ")}</div>;
          if (!item || typeof item !== "object") throw Error();
          return <div key={id}>{label}{Object.entries(item).filter(([name,v]) =>
            !(key === "task_limits" && name === "max_principal" &&
              (review.changes.group_budgets || entries.length === 1 && v === review.changes.max_principal))).map(([name,v]) =>
            <div key={name}>{zh && captions[name] || name.replaceAll("_"," ")} · {format(name,String(v))}</div>)}</div>;
        });
      } catch { return value; }
    }
    if (key === "scope" && value === "strategy:desk-tickets") return "Manual · " + value;
    if (zh && key === "check") return value === "PLAN_ONLY" ? "仅方案检查" : value === "PREFLIGHTED" ? "已通过预检" : value;
    if (zh && key === "contract_kind") return value === "CONTINUOUS" ? "持续" : value === "SINGLE_EXECUTION" ? "单次" : value;
    if (key === "limited_by") {
      const terms:Record<string,string> = zh
        ? {manual:"手动可用",grant:"授权剩余",task:"分组余量",service:"服务剩余额度",cash:"分账可转现金",funding_limit:"扣除占用及费用预留后的可分额度"}
        : {manual:"Manual free",grant:"Grant left",task:"Group left",service:"Remaining service capacity",cash:"Transferable cash",funding_limit:"Available after holds and fee reserves"};
      return value.split(", ").map(term => terms[term] ?? term).join(zh ? "、" : ", ");
    }
    if (key === "rotations" && value) {
      try {
        if (Object.keys(JSON.parse(review.changes.task_limits)).length === 1) return zh ? "是" : "Yes";
      } catch { return value; }
    }
    if (["rotations","affected_strategies"].includes(key) && !value) return zh ? "无" : "None";
    if (key === "immediate_trigger") return zh ? ({YES:"是",NO:"否",UNKNOWN:"待核对"} as Record<string,string>)[value] ?? value : value;
    if (key === "before" && value === "UNSET") return zh ? "未设置" : "Unset";
    if (key === "before" && value === "LATCHED") return zh ? "保护已触发" : "Protection triggered";
    if (key === "target_quantity" && value === "PROGRAM")
      return zh ? "按已审核的策略规则决定" : "Determined by the approved strategy rules";
    if (key === "target_quantity") return <>{value} · {zh ? "按卖一价买入，即成即撤" : "Buy at best ask, immediate or cancel"}</>;
    if (/^\d+$/.test(value)) {
      if (key.endsWith("_at_ms")) return <FundingTime ms={Number(value)}/>;
      if (key.endsWith("_bps") || (review.changes.metric === "drawdown_bps" && ["value","before"].includes(key))) return Number(value)/100 + "%";
    }
    if (zh && key === "metric") return value === "daily_loss" ? "每日亏损" : value === "drawdown_bps" ? "最大回撤" : value;
    if (zh && ["allow_additional_principal","revoked","target_1_add","target_2_add"].includes(key))
      return value === "true" ? "是" : value === "false" ? "否" : value;
    return value;
  }
  if (review.action === "exit_position") {
    const {changes:c} = review;
    return <>
      <p>{zh ? "归还持仓至原手动账本，不发单、不划转现金或本金。授权保持撤销。"
        : "Return holdings to the original Manual book. No order is placed, cash and principal stay unchanged, and the grant stays revoked."}</p>
      <dl>
        <div><dt>{zh ? "交易标的" : "Instrument"}</dt><dd>{c.instrument}</dd></div>
        <div><dt>{zh ? "归还数量" : "Quantity to return"}</dt><dd><b>{c.quantity} {c.asset}</b></dd></div>
        <div><dt>{c.strategy_id} · {zh ? "可用持仓" : "Available"}</dt><dd>{c.available_before} → <b>{c.available_after} {c.asset}</b></dd></div>
        <div><dt>Manual · {zh ? "可用持仓" : "Available"}</dt><dd>{c.desk_before} → <b>{c.desk_after} {c.asset}</b></dd></div>
        <div><dt>{zh ? "预览截止" : "Review expires"}</dt><dd><FundingTime ms={review.expires_at_ms}/></dd></div>
      </dl>
      <details><summary>{zh ? "核对记录编号" : "Record references"}</summary><dl>
        <div><dt>{zh ? "分账" : "Allocation"}</dt><dd>{c.allocation_id}</dd></div>
        <div><dt>{zh ? "资金版本" : "Financial revision"}</dt><dd>{c.financial_revision}</dd></div>
      </dl></details>
      {review.warnings.map((warning,index) => <p role="alert" key={index}>{warning}</p>)}
    </>;
  }
  const paired = [
    ["manual","手动可用","Manual free"], ["managed",review.action === "split" ? "源分账本金" : "分账本金",
      review.action === "split" ? "Source allocation principal" : "Allocation principal"],
    ["task","分组余量","Group remaining"], ["grant","授权剩余","Grant remaining"],
  ].filter(([name]) => [name + "_before",name + "_after"].every(k=>Object.hasOwn(review.changes,k)));
  const pairedKeys = new Set(paired.flatMap(([k]) => [k + "_before",k + "_after"]));
  const ownerRisk = ["risk_set","risk_disable","risk_resume"].includes(review.action);
  const priority = ownerRisk ? ["scope","metric","before","value","reason","revision","immediate_trigger","grant_id","grant_generation","financial_revision"] : ["previous_max_principal","max_principal","committed","previous_expires_at_ms","expires_at_ms","amount","principal_amount","other_cash","asset","fee","maximum","limited_by","target_1","target_1_amount","target_2","target_2_amount"];
  const internal = ownerRisk ? ["task_id","allocation_id"] : ["task_id", "allocation_id", "grant_id", "grant_generation", "financial_revision"];
  const extras = Object.keys(review.changes).filter(k =>
    !(review.action === "renew" && k === "operation" && ["UNCHANGED","EXTEND_GRANT"].includes(review.changes[k])) &&
    !pairedKeys.has(k) && !priority.includes(k) && !internal.includes(k));
  const row = (key:string) => Object.hasOwn(review.changes,key) && <div key={key}>
    <dt>{review.action === "risk_resume" && key === "before" ? (zh ? "当前状态" : "Current state")
      : zh && captions[key] || (key === "other_cash" ? "Surplus portion" : key.replaceAll("_"," ").replace(/ (ms|bps)$/, ""))}</dt>
    <dd>{format(key,review.changes[key])}</dd>
  </div>;
  return <>
    {review.action === "renew" && <p role="alert">{renewalText(review,zh).impact}</p>}
    <dl>
      {priority.map(row)}
      {paired.map(([k,cn,en]) => <div key={k}>
        <dt>{zh ? cn : en}</dt><dd>{format(k+"_before",review.changes[k+"_before"])} → <b>{format(k+"_after",review.changes[k+"_after"])}</b></dd>
      </div>)}
      {extras.map(row)}
      <div><dt>{zh ? "预览截止" : "Review expires"}</dt><dd><FundingTime ms={review.expires_at_ms}/></dd></div>
    </dl>
    {internal.some(k => Object.hasOwn(review.changes,k)) &&
      <details><summary>{zh ? "核对记录编号" : "Record references"}</summary><dl>{internal.map(row)}</dl></details>}
    {review.warnings.map((warning,index) => <p role="alert" key={index}>{warning}</p>)}
  </>;
}
