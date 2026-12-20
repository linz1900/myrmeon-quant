import { useState } from "react";
import type { FundingAction, FundingBook, FundingInput, FundingView } from "../../fundingApi";

type Translate = (cn: string, en: string) => string;
type Fields = { t: Translate; view: FundingView; action: FundingAction; book?: FundingBook; strategyId?: string };

function percentage(value: string, t: Translate) {
  if (!/^\d{1,3}(\.\d{1,2})?$/.test(value)) throw Error(t("百分比最多两位小数。","Enter a percentage with up to two decimal places."));
  const [units, fraction = ""] = value.split(".");
  const bps = Number(units + fraction.padEnd(2, "0"));
  if (bps > 10000) throw Error(t("百分比不得超过 100%。","Percentage cannot exceed 100%."));
  return String(bps);
}

export function fundingInput(form: HTMLFormElement, { t, view, action, book }: Fields): FundingInput {
  const data = new FormData(form);
  const field = (key: string) => String(data.get(key) ?? "").trim();
  const amount = (key = "amount") => {
    const value = field(key);
    if (!/^\d{1,18}(\.\d{1,8})?$/.test(value) || !/[1-9]/.test(value))
      throw Error(t("请输入正金额，整数最多 18 位，小数最多 8 位。","Enter a positive amount with up to 18 whole and 8 fractional digits."));
    return value;
  };
  const expiry = () => {
    if (data.has("minutes")) {
      const minutes = Number(field("minutes"));
      const end = Date.now() + minutes * 60000;
      if (!Number.isSafeInteger(minutes) || minutes < 1 || !view.grant || end > view.grant.expires_at_ms)
        throw Error(t("合同有效期必须在授权期限内。","Contract must expire within the grant."));
      return String(end);
    }
    const days = Number(field("days"));
    if (!Number.isSafeInteger(days) || days < 1 || days > 1000000) throw Error(t("请输入有效天数。","Enter a valid number of days."));
    return String(Date.now() + days * 86400000);
  };
  const target = (suffix = "") => ({
    strategy_id: field("strategy" + suffix), allocation_id: crypto.randomUUID(),
    amount: amount("amount" + suffix), allow_additional_principal: data.has("add" + suffix)
  });
  const allocation_id = book?.allocation_id;
  const strategy_id = book?.strategy_id ?? field("strategy");
  const task_id = field("task");
  const reason = field("reason");
  if (data.has("reason") && !reason) throw Error(t("请填写原因。","Enter a reason."));
  switch (action) {
    case "authorize": {
      const strategy_ids = [strategy_id, ...field("extra").split(/\r?\n/).map(s => s.trim()).filter(Boolean)];
      if (!strategy_id || new Set(strategy_ids).size !== strategy_ids.length)
        throw Error(t("请核对策略编号，不能重复。","Enter distinct strategy IDs."));
      return {action, grant_id: crypto.randomUUID(), task_id, strategy_ids,
        max_principal: amount(), task_limit: field("limit") ? amount("limit") : amount(),
        max_reinvest_bps: view.personal ? "0" : percentage(field("rate"), t), expires_at_ms: expiry(),
        allow_additional_principal: data.has("add"), allow_rotation: data.has("rotate")};
    }
    case "renew": return {action, expires_at_ms: expiry()};
    case "revoke": return {action};
    case "allocate": return {action, task_id, ...target()};
    case "split": {
      const allocations = [target("1"), target("2")];
      if (allocations[0].strategy_id === allocations[1].strategy_id) throw Error(t("请选择两个不同的策略。","Select two distinct strategies."));
      return {action, allocation_id, allocations};
    }
    case "add": case "return": case "exit": return {action, allocation_id, amount: amount()};
    case "profit_policy": {
      const reinvest_bps = percentage(field("rate"), t);
      const cap = view.grant?.max_reinvest_bps;
      if (cap == null || Number(reinvest_bps) > cap) throw Error(t("请核对授权上限。","Check the authorized maximum."));
      return {action, allocation_id, reinvest_bps, ...(field("period") && {period_ms: field("period")})};
    }
    case "settle": return {action, allocation_id};
    case "risk_set": case "risk_select": {
      const metric = field("metric");
      const value = metric === "daily_loss" ? amount() : percentage(field("amount"), t);
      if (value === "0") throw Error(t("阈值必须大于零。","Threshold must be positive."));
      return {action, strategy_id, metric, value, reason, ...(allocation_id && {allocation_id})};
    }
    case "paper_recovery": return {action, approval_id: field("approval"), reason};
    case "paper_once":
      if (field("execution")) return {action, execution_id: field("execution")};
      return {action, allocation_id, strategy_id, expires_at_ms: expiry()};
    case "paper_activate": case "contract_check":
      return {action, ...(allocation_id && {allocation_id}), strategy_id, expires_at_ms: expiry(),
        ...(action === "contract_check" && {contract_kind: field("kind")})};
  }
}

export function FundingForm({ t, view, action, book, strategyId }: Fields) {
  const [daily, setDaily] = useState(true);
  const asset = view.asset ?? "—";
  const available = view.strategies.filter(id => !view.books.some(b => b.strategy_id === id));
  const strategies = action === "allocate" || action === "contract_check" ? available : view.strategies;
  const select = (name: string, label: string, options: string[], selected?: string) =>
    <label>{label}<select name={name} required defaultValue={selected ? options.includes(selected) ? selected : "" : options.length === 1 ? options[0] : ""}>
      <option value="">{options.length ? t("请选择","Select") : t("无可用选项，请刷新账户","None available. Refresh account.")}</option>
      {options.map(id => <option key={id}>{id}</option>)}
    </select></label>;
  const strategy = select("strategy", t("策略","Strategy"), strategies, strategyId);
  const preselected = strategyId?.trim() && strategyId.length <= 128 &&
    (!strategies.length || strategies.includes(strategyId));
  const task = action === "authorize" && !view.tasks.length
    ? <label>{t("任务名称","Task name")}<input name="task" required maxLength={64} defaultValue={preselected ? "main" : ""}/></label>
    : select("task", t("所属任务","Task"), view.tasks, book?.task_id);
  const days = <label>{t("从预览起有效天数","Valid days from preview")}<input required type="number" min="1" name="days" defaultValue="30"/></label>;
  const duration = <>
    <label>{t("合同有效期（分钟）","Contract duration (minutes)")}<input type="number" name="minutes" min="1" required/></label>
    {view.grant && <small>{t("授权截止","Grant expires")} · {new Date(view.grant.expires_at_ms).toLocaleString()}</small>}
  </>;
  const money = (suffix = "", label = t("金额","Amount"), required = true) =>
    <label>{label} · {asset}<input name={"amount" + suffix} required={required} inputMode="decimal" maxLength={27}/></label>;
  const add = (suffix = "") => <label><input type="checkbox" name={"add" + suffix}/>{t("允许以后手动确认追加","Allow future manual top-ups")}</label>;
  const reason = <label>{t("原因","Reason")}<input name="reason" required maxLength={action === "paper_recovery" ? 240 : 512}/></label>;
  const risk = book?.risk ?? view.risk;
  const rate = (bps?: number) => bps == null ? "—" : bps / 100 + "%";
  switch (action) {
    case "authorize": return <>
      <p>{t("先审核授权，核对授权成功后再分配本金。","Review the grant first. Verify approval before allocating principal.")}</p>
      {task}{strategies.length ? strategy : <label>{t("策略编号","Strategy ID")}<input name="strategy" required defaultValue={strategyId} maxLength={128}/></label>}{money("", t("循环本金上限","Revolving principal limit"))}
      <details><summary>{t("高级选项","Advanced options")}</summary>
        <label>{t("另行授权的策略编号（每行一个，可留空）","Additional authorized strategy IDs (one per line, optional)")}<textarea name="extra"/></label>
        <label>{t("任务上限（留空沿用本金上限）","Task limit (defaults to principal limit)")}<input name="limit" inputMode="decimal"/></label>
        {view.personal
          ? <p>{t("个人实盘仅授权本金，最高复投比例固定为 0%。","Personal Live grants cover principal only. Maximum reinvestment is 0%.")}</p>
          : <label>{t("最高复投比例","Maximum reinvestment")} %<input name="rate" inputMode="decimal" defaultValue="0"/></label>}
        {days}{add()}<label><input type="checkbox" name="rotate"/>{t("允许在授权范围内轮换","Allow rotation within the grant")}</label>
      </details>
      <small>{t("仅授权列出的策略，不划款。亏损不恢复额度。","Only listed strategies are authorized. No transfer. Losses do not restore capacity.")}</small>
    </>;
    case "renew": return days;
    case "revoke": return <p>{t("请核对受影响的策略及未结订单。","Review affected strategies and outstanding orders.")}</p>;
    case "allocate": return <>{task}{strategy}{money()}{add()}</>;
    case "add": return <><p>{t("追加由你决定，不自动补亏。","Choose the top-up amount. Losses are not automatically replenished.")}</p>{money()}</>;
    case "return": case "exit": return <>
      <p>{t("可退本金","Returnable principal")} · {book?.returnable ?? "—"} {asset}</p>
      {money("", t("实退本金","Principal to return"))}</>;
    case "split": return <>
      <p>{t("同一任务下拆为两笔。损失和收益水位保留在原账。","Split within this task. Losses and the profit watermark stay with the source.")}</p>
      {["1","2"].map(n => <fieldset key={n}><legend>{t("目标","Target")} {n}</legend>
        {select("strategy"+n, t("策略","Strategy"), available)}{money(n)}{add(n)}</fieldset>)}</>;
    case "profit_policy": return <>
      <p>{t("当前复投","Current rate")} {rate(book?.reinvest_bps)} · {t("授权上限","Maximum")} {rate(view.grant?.max_reinvest_bps)}</p>
      <label>{t("复投比例","Reinvestment")} %<input name="rate" required inputMode="decimal" defaultValue={book?.reinvest_bps == null ? "" : book.reinvest_bps / 100}/></label>
      <label>{t("结算周期","Settlement interval")}<select name="period" defaultValue={book?.period_ms || ""}>
        <option value="">{t("仅手动","Manual only")}</option><option value="86400000">{t("每 24 小时","Every 24 hours")}</option>
        <option value="604800000">{t("每 7 天","Every 7 days")}</option>
        {!!book?.period_ms && ![86400000,604800000].includes(book.period_ms) && <option value={book.period_ms}>{book.period_ms} ms</option>}
      </select></label><small>{t("设置周期将从保存时重新排期。","Saving an interval resets the schedule.")}</small></>;
    case "settle": return <p>{t("按当前政策结算","Settle under current policy")} · {rate(book?.reinvest_bps)} · {t("净收益","Net profit")} {book?.profit ?? "—"} {asset} · {t("收益高水位","High watermark")} {book?.profit_high_water ?? "—"} {asset}</p>;
    case "risk_set": case "risk_select": return <>
      {!book && strategy}
      <label>{t("保护指标","Protection metric")}<select name="metric" onChange={e => setDaily(e.target.value === "daily_loss")}>
        <option value="daily_loss">{t("每日亏损上限","Daily loss limit")}</option><option value="drawdown_bps">{t("最大回撤","Maximum drawdown")}</option>
      </select></label>
      <small>{t("当前上限","Current limit")} {daily ? risk?.daily_loss ?? "—" : rate(risk?.drawdown_bps)} · {t("仅允许首设或收紧","Initial setup or tightening only")}</small>
      <label>{t("新阈值","New threshold")} · {daily ? asset : "%"}<input key={String(daily)} name="amount" required inputMode="decimal"/></label>{reason}</>;
    case "paper_recovery": return <>{select("approval",t("匹配审批","Matching approval"),view.approvals ?? [])}{reason}</>;
    case "paper_once": return !book ? select("execution",t("预备单次合同","Prepared single execution"),view.contracts ?? []) : duration;
    case "paper_activate": return duration;
    case "contract_check": return <>
      {!book && <><p>{t("尚未分账，仅检查方案。分账后需正式预检。","Plan check only. Run formal preflight after allocation.")}</p>{strategy}</>}
      <label>{t("合同类型","Contract type")}<select name="kind" required>
        {(!book || book.allowed_actions.includes("paper_activate")) && <option value="CONTINUOUS">{t("持续","Continuous")}</option>}
        {(!book || book.allowed_actions.includes("paper_once")) && <option value="SINGLE_EXECUTION">{t("单次","Single execution")}</option>}
      </select></label>
      {duration}<small>{t("检查不划款，也不启动策略。","Checking does not transfer funds or start a strategy.")}</small></>;
  }
}
