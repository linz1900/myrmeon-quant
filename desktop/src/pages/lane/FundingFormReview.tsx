import type { FundingReview } from "../../fundingApi";

const captions: Record<string,string> = {
  target_quantity:"目标数量",fee_bps:"模拟费率",asset:"币种", fee:"费用", grant_id:"授权编号", grant_generation:"授权代次", expires_at_ms:"有效期至", previous_expires_at_ms:"原有效期至",
  max_cumulative_notional:"累计名义金额上限", max_principal:"本金上限", max_reinvest_bps:"最高复投", instruments:"市场", task_limits:"任务上限", strategies:"授权策略", rotations:"轮换范围",
  affected_strategies:"受影响策略", revoked:"撤销", task_id:"任务", strategy_id:"策略", allocation_id:"分账", allow_additional_principal:"允许追加",
  amount:"金额", maximum:"本次上限", limited_by:"限制来源", manual_before:"手动可用 · 原", manual_after:"手动可用 · 新",
  grant_before:"授权剩余 · 原", grant_after:"授权剩余 · 新", task_before:"任务剩余 · 原", task_after:"任务剩余 · 新",
  managed_before:"在管本金 · 原", managed_after:"在管本金 · 新", loss:"损失占额", profit_high_water:"收益高水位",
  target_1:"目标一",target_2:"目标二",target_1_amount:"金额一",target_2_amount:"金额二",target_1_add:"目标一允许追加",target_2_add:"目标二允许追加",
  other_cash:"其他现金", before_reinvest_bps:"原复投比例", reinvest_bps:"复投比例",period_ms:"结算周期",net_realized_profit:"已实现净收益",
  increment:"新增可结算",reinvested:"复投",retained:"留存",metric:"保护指标",before:"原阈值",value:"新阈值",reason:"原因",revision:"版本",
  immediate_trigger:"立即触发", approval_id:"审批编号", execution_id:"执行编号", contract_id:"合同编号",contract_kind:"合同类型",
  preflight_expires_at_ms:"预检到期",contract_expires_at_ms:"合同到期",next_settlement_at_ms:"下次结算",market:"市场",kind:"类型",instrument:"交易标的",scope:"范围",strategy_version:"策略版本",check:"检查结果",
  stop:"紧急停止", sending:"发送权限", economic:"经济状态", environment:"环境", account_id:"账户",
};

export function FundingTime({ms}:{ms:number}) {
  const date = new Date(ms);
  return Number.isFinite(date.getTime()) ?
    <details><summary>{date.toLocaleString()}</summary>{date.toUTCString()}</details> : <>—</>;
}

export function FundingFormReview({review, zh}:{review:FundingReview;zh:boolean}) {
  function format(key:string, value:string): React.ReactNode {
    if (key === "task_limits" || key === "strategies") {
      try {
        return Object.entries(JSON.parse(value)).map(([id,item]) => {
          if (Array.isArray(item)) return <div key={id}>{id} · {item.join(", ")}</div>;
          if (!item || typeof item !== "object") throw Error();
          return <div key={id}>{id}{Object.entries(item).map(([name,v]) =>
            <div key={name}>{zh && captions[name] || name.replaceAll("_"," ")} · {format(name,String(v))}</div>)}</div>;
        });
      } catch { return value; }
    }
    if (zh && key === "check") return value === "PLAN_ONLY" ? "仅方案检查" : value === "PREFLIGHTED" ? "已通过预检" : value;
    if (zh && key === "contract_kind") return value === "CONTINUOUS" ? "持续" : value === "SINGLE_EXECUTION" ? "单次" : value;
    if (key === "limited_by" && zh) {
      const terms:Record<string,string> = {manual:"手动可用",grant:"授权剩余",task:"任务剩余",managed:"分账本金"};
      return value.split(", ").map(term => terms[term] ?? term).join("、");
    }
    if (["rotations","affected_strategies"].includes(key) && !value) return zh ? "无" : "None";
    if (key === "immediate_trigger") return zh ? ({YES:"是",NO:"否",UNKNOWN:"待核对"} as Record<string,string>)[value] ?? value : value;
    if (key === "period_ms" && value === "MANUAL") return zh ? "仅手动" : "Manual only";
    if (["before","before_reinvest_bps"].includes(key) && value === "UNSET") return zh ? "未设置" : "Unset";
    if (key === "target_quantity" && value === "PROGRAM")
      return zh ? "按已审核的策略规则决定" : "Determined by the approved strategy rules";
    if (key === "target_quantity") return <>{value} · {zh ? "按卖一价买入，即成即撤" : "Buy at best ask, immediate or cancel"}</>;
    if (/^\d+$/.test(value)) {
      if (key.endsWith("_at_ms")) return <FundingTime ms={Number(value)}/>;
      if (key.endsWith("_bps") || (review.changes.metric === "drawdown_bps" && ["value","before"].includes(key))) return Number(value)/100 + "%";
      if (key === "period_ms") return value + " ms";
    }
    if (zh && key === "metric") return value === "daily_loss" ? "每日亏损" : value === "drawdown_bps" ? "最大回撤" : value;
    if (zh && ["allow_additional_principal","revoked","target_1_add","target_2_add"].includes(key))
      return value === "true" ? "是" : value === "false" ? "否" : value;
    return value;
  }
  const paired = [
    ["manual","手动可用","Manual free"], ["managed",review.action === "split" ? "源分账本金" : "分账本金",
      review.action === "split" ? "Source allocation principal" : "Allocation principal"],
    ["task","任务剩余","Task remaining"], ["grant","授权剩余","Grant remaining"],
  ].filter(([name]) => [name + "_before",name + "_after"].every(k=>Object.hasOwn(review.changes,k)));
  const pairedKeys = new Set(paired.flatMap(([k]) => [k + "_before",k + "_after"]));
  const priority = ["amount","asset","fee","maximum","limited_by","target_1","target_1_amount","target_2","target_2_amount"];
  const extras = Object.keys(review.changes).filter(k => !pairedKeys.has(k) && !priority.includes(k));
  const row = (key:string) => Object.hasOwn(review.changes,key) && <div key={key}>
    <dt>{zh && captions[key] || key.replaceAll("_"," ").replace(/ (ms|bps)$/, "")}</dt>
    <dd>{format(key,review.changes[key])}</dd>
  </div>;
  return <>
    <dl>
      {priority.map(row)}
      {paired.map(([k,cn,en]) => <div key={k}>
        <dt>{zh ? cn : en}</dt><dd>{review.changes[k+"_before"]} → <b>{review.changes[k+"_after"]}</b></dd>
      </div>)}
      {extras.map(row)}
      <div><dt>{zh ? "预览截止" : "Review expires"}</dt><dd><FundingTime ms={review.expires_at_ms}/></dd></div>
    </dl>
    {review.warnings.map((warning,index) => <p role="alert" key={index}>{warning}</p>)}
  </>;
}
