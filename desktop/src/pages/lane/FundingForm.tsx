import { useState } from "react";
import type { FundingAction, FundingBook, FundingInput, FundingView } from "../../fundingApi";

type Translate = (cn: string, en: string) => string;
type Fields = { t: Translate; view: FundingView; action: FundingAction; book?: FundingBook; strategyId?: string };

function localDeadline(ms?: number) {
  if (ms == null || !Number.isFinite(new Date(ms).getTime())) return "";
  return new Date(ms - new Date(ms).getTimezoneOffset()*60000).toISOString().slice(0,-1);
}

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
    if (action === "renew") {
      const grant = view.grant;
      const next = field("deadline");
      const now = Date.now();
      const end = grant && next === localDeadline(grant.expires_at_ms) ? grant.expires_at_ms : new Date(next).getTime();
      if (!grant || !Number.isSafeInteger(end) || end <= now)
        throw Error(t("请选择未来的截止时间。","Choose a future expiry."));
      if (grant.expired && end <= grant.expires_at_ms)
        throw Error(t("已到期授权必须延长至原截止时间之后。","An expired grant requires a later expiry."));
      return String(end);
    }
    const days = Number(field("days"));
    if (!Number.isSafeInteger(days) || days < 1 || days > 1000000) throw Error(t("请输入有效天数。","Enter a valid number of days."));
    return String(Date.now() + days * 86400000);
  };
  const target = (suffix = "") => {
    const id = field("strategy" + suffix);
    const existing = view.books.find(b => b.strategy_id === id);
    return {strategy_id: id, allocation_id: existing?.allocation_id ?? crypto.randomUUID(),
      amount: amount("amount" + suffix),
      allow_additional_principal: existing?.allow_additional_principal ?? data.has("add" + suffix)};
  };
  const allocation_id = book?.allocation_id;
  const strategy_id = book?.strategy_id ?? field("strategy");
  const reason = field("reason");
  if (data.has("reason") && !reason) throw Error(t("请填写原因。","Enter a reason."));
  switch (action) {
    case "authorize": {
      const strategy_ids = [strategy_id, ...field("extra").split(/\r?\n/).map(s => s.trim()).filter(Boolean)];
      if (!strategy_id || new Set(strategy_ids).size !== strategy_ids.length)
        throw Error(t("请核对策略编号，不能重复。","Enter distinct strategy IDs."));
      return {action, grant_id: crypto.randomUUID(), task_id: "desktop", strategy_ids,
        max_principal: amount(), task_limit: amount(),
        expires_at_ms: expiry(),
        allow_additional_principal: data.has("add"), allow_rotation: data.has("rotate")};
    }
    case "renew": {
      const expires_at_ms = expiry();
      const groups = Object.keys(view.grant?.groups ?? {});
      const limits = groups.map((id,index) => [id, "group"+index]);
      const independent = limits.some(([,key]) => data.has(key));
      return {action, expires_at_ms, max_principal: amount(),
        ...(independent && {task_limits: Object.fromEntries(limits.map(([id,key]) => [id,amount(key)]))})};
    }
    case "revoke": return {action};
    case "allocate": {
      const task_id = view.allocation_targets?.[strategy_id] ?? (view.tasks.length === 1 ? view.tasks[0] : undefined);
      if (!task_id) throw Error(t("请核对目标策略的授权。","Verify this strategy’s funding permissions."));
      return {action, task_id, ...target()};
    }
    case "split": {
      const allocations = data.has("strategy2") ? [target("1"), target("2")] : [target("1")];
      if (allocations[0].strategy_id === allocations[1]?.strategy_id) throw Error(t("请选择两个不同的策略。","Select two distinct strategies."));
      return {action, allocation_id, allocations};
    }
    case "add": case "return": case "exit": return {action, allocation_id, amount: amount()};
    case "risk_set": case "risk_disable": case "risk_resume": {
      const scope = book ? "strategy:" + book.strategy_id : field("scope");
      if (!book && !["account","strategy:desk-tickets"].includes(scope)) throw Error(t("请选择保护范围。","Select a protection scope."));
      if (!reason || new TextEncoder().encode(reason).length > 512) throw Error(t("原因必填，UTF-8 编码最多 512 字节。","Enter a reason of up to 512 UTF-8 bytes."));
      const input = {action, scope, reason, ...(book && {strategy_id:book.strategy_id,allocation_id:book.allocation_id})};
      if (action === "risk_resume") return input;
      const metric = field("metric");
      if (!["daily_loss","drawdown_bps"].includes(metric)) throw Error(t("请选择保护指标。","Select a protection metric."));
      if (action === "risk_disable") return {...input, metric};
      const value = metric === "daily_loss" ? amount() : percentage(field("amount"), t);
      if (value === "0") throw Error(t("阈值必须大于零。","Threshold must be positive."));
      return {...input, metric, value};
    }
    case "risk_select": {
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
  const [two, setTwo] = useState(false);
  const [custom, setCustom] = useState(false);
  const [selected, setSelected] = useState<Record<string,string>>({});
  const [transfer, setTransfer] = useState("");
  const asset = view.asset ?? "—";
  const available = view.strategies.filter(id => !view.books.some(b => b.strategy_id === id));
  const strategies = action === "allocate" && view.allocation_targets ? Object.keys(view.allocation_targets)
    : action === "allocate" || action === "contract_check" ? available : view.strategies;
  const group = book && view.grant?.groups?.[book.task_id];
  const targets = group?.targets?.filter(id => id !== book?.strategy_id) ?? [];
  const select = (name: string, label: string, options: string[], selected?: string) =>
    <label>{label}<select name={name} required onChange={e => setSelected(v => ({...v,[name]:e.target.value}))} defaultValue={selected ? options.includes(selected) ? selected : "" : options.length === 1 ? options[0] : ""}>
      <option value="">{options.length ? t("请选择","Select") : t("无可用选项，请刷新账户","None available. Refresh account.")}</option>
      {options.map(id => <option key={id}>{id}</option>)}
    </select></label>;
  const strategy = select("strategy", t("策略","Strategy"), strategies, strategyId);
  const selectedId = selected.strategy ?? strategyId ?? (strategies.length === 1 ? strategies[0] : "");
  const allocationGroup = view.grant?.groups?.[view.allocation_targets?.[selectedId] ?? view.tasks[0]];
  const days = <label>{t("从预览起有效天数","Valid days from preview")}<input required type="number" min="1" name="days" defaultValue="30"/></label>;
  const duration = <>
    <label>{t("合同有效期（分钟）","Contract duration (minutes)")}<input type="number" name="minutes" min="1" required/></label>
    {view.grant && <small>{t("授权截止","Grant expires")} · {new Date(view.grant.expires_at_ms).toLocaleString()}</small>}
  </>;
  const money = (suffix = "", label = t("金额","Amount"), required = true) =>
    <label>{label} · {asset}<input name={"amount" + suffix} required={required} inputMode="decimal" maxLength={27}/></label>;
  const add = (suffix = "") => <label><input type="checkbox" name={"add" + suffix}/>{t("本分账允许追加及接收划入（分账间调配另需授权）","Allow top-ups and incoming transfers. Transfers between books require group permission")}</label>;
  const reason = <label>{t("原因","Reason")}<input name="reason" required maxLength={action === "paper_recovery" ? 240 : 512}/></label>;
  const [ownerScope,setOwnerScope] = useState("account");
  const risk = action === "risk_select" ? book?.risk ?? view.risk
    : book ? book.risk : ownerScope === "account" ? view.risk : view.manual_risk;
  const rate = (bps?: number) => bps == null ? "—" : bps / 100 + "%";
  switch (action) {
    case "authorize": return <>
      <p>{t("本人确认从 Manual 向下列策略投入资金的权限。授权后另行确认每次划拨，不会自动交易。","Approve owner-only funding from Manual for the listed strategies. Each transfer requires a separate confirmation. No trading starts.")}</p>
      {strategies.length ? strategy : <label>{t("首个策略编号","First strategy ID")}<input name="strategy" required defaultValue={strategyId} maxLength={128}/></label>}
      <label>{t("其他策略编号（可选，每行一个）","Other strategy IDs (optional, one per line)")}<textarea name="extra" rows={2}/></label>
      {money("", t("名单共享的投入上限","Shared funding limit"))}
      {view.account_limit && <p>{t("账户上限","Account limit")} · {view.account_limit} {asset}</p>}{days}
      <label><input type="checkbox" name="add"/>{t("允许从 Manual 追加和向已有分账划入，仍须本人确认","Allow top-ups from Manual and transfers into existing books with owner confirmation")}</label>
      <label><input type="checkbox" name="rotate"/>{t("允许在名单内调配资金，包括转给其他策略","Allow transfers between the listed strategies")}</label>
      <small>{t("首次划款后，再从 Manual 给其他策略划款需要同时允许追加和调配。亏损继续占用额度。调整预算和续期均不会更改名单或上述权限。","Funding another strategy from Manual after the first transfer requires both permissions. Losses still count against the limit. Renewal and budget changes preserve the list and permissions.")}</small>
    </>;
    case "renew": {
      const grant = view.grant;
      const expired = grant?.expired || (grant?.expires_at_ms ?? 0) <= Date.now();
      return <>
        <p>{t("当前预算","Current budget")} · {grant?.principal_limit ?? "—"} {asset}</p>
        <p>{t("已占额度（含历史亏损）","Committed, including historical losses")} · {grant?.committed ?? "—"} {asset}</p>
        <label>{t("投入总预算","Total funding budget")} · {asset}
          <input name="amount" required inputMode="decimal" maxLength={27} defaultValue={grant?.principal_limit}/>
          <small>{t("可升可降。总预算须为正数，不能低于已占额度或高于账户上限。","The positive budget must cover existing commitments and stay within the account limit.")}</small>
        </label>
        {view.account_limit && <p>{t("账户上限","Account limit")} · {view.account_limit} {asset}</p>}
        {grant?.shared_budget && <label><input type="checkbox" checked={custom} onChange={e=>setCustom(e.target.checked)}/>
          {t("单独设置这组策略的上限（默认与总预算相同）","Set a separate group limit (defaults to the total budget)")}</label>}
        {(!grant?.shared_budget || custom) && <>
          <small>{t("分组上限须覆盖本组已占额度，且不能超过总预算。","Each group limit must cover its commitments and stay within the total budget.")}</small>
          {Object.entries(grant?.groups ?? {}).map(([id,group],index) =>
            <label key={id}>{group.strategies.join(", ")} · {t("已占额度","Committed")} {group.committed ?? "—"} {asset}
              <input name={"group"+index} required inputMode="decimal" maxLength={27} defaultValue={group.max_principal}/>
            </label>)}
        </>}
        <p>{t("当前截止","Current expiry")} · {grant && new Date(grant.expires_at_ms).toLocaleString()}</p>
        <label>{t("新截止时间（本地时间）","Expiry (local time)")}
          <input type="datetime-local" required name="deadline" step="0.001" defaultValue={localDeadline(grant?.expires_at_ms)}/>
          <small>{expired
            ? t("授权已到期。新截止时间须在未来并晚于原截止时间。","Choose a future expiry later than the expired deadline.")
            : t("可沿用原期限、提前或延后，截止时间须在未来。","Keep, shorten or extend the term. The deadline must be in the future.")}</small>
        </label>
        <small>{t("本次不划款、不补亏，不更改策略名单或调配权限。","No cash transfer, loss replenishment, strategy list or transfer permission change.")}</small>
      </>;
    }
    case "revoke": return <p>{t("撤销后不能续期。请核对受影响的策略及未结订单，待责任核清后再转回 Manual。","Revocation prevents renewal. Check affected strategies and open orders. Return cash to Manual after reconciliation.")}</p>;
    case "allocate": return <>
      {strategy}{money()}{allocationGroup?.allow_additional_principal && add()}
      <small>{t("资金从 Manual 划入所选策略分账。划拨后须单独确认策略合同。","Funds move from Manual to this strategy book. Review the strategy contract separately.")}</small>
    </>;
    case "add": return <><p>{t("从 Manual 划入指定金额，不自动补亏。","Transfer the specified amount from Manual. Losses are not automatically replenished.")}</p>{money()}</>;
    case "return": case "exit": return <>
      <p>{t("可转出总额","Transferable cash")} · {book?.returnable ?? "—"} {asset}</p>
      <label>{t("转回 Manual 的总额","Total to return to Manual")} · {asset}
        <input name="amount" required inputMode="decimal" maxLength={27} value={transfer} onChange={e=>setTransfer(e.target.value)}/>
      </label>
      <button type="button" className="ghost" onClick={()=>setTransfer(book?.returnable ?? "")}>{t("全部转出","Transfer all")}</button>
      <p>{t("先转出盈余，余额不足时再转出本金。仅退回的本金释放占额。转回 Manual 后可用于手动交易。","Transfer surplus first, then principal. Only returned principal releases commitments. Manual funds can be traded.")}</p>
    </>;
    case "split": return <>
      <p>{t("可转出总额","Transferable cash")} · {book?.returnable ?? "—"} {asset}</p>
      <small>{t("按目标顺序优先划转盈余，再划转本金。交易损益仍归原策略。向已有分账划入时，目标和所属分组须允许追加。涉及的合同、持仓及订单责任须核清。","Surplus transfers first in destination order. PnL stays with its source. Existing destinations and their group must allow top-ups. Contracts, positions and orders must be cleared.")}</small>
      {(two ? ["1","2"] : ["1"]).map(n => {
        const id = selected["strategy"+n] ?? (targets.length === 1 ? targets[0] : "");
        const existing = view.books.some(b=>b.strategy_id === id);
        return <fieldset key={n}><legend>{t("目标","Target")} {n}</legend>
          {select("strategy"+n, t("策略","Strategy"), targets)}{money(n)}
          {existing ? <small>{t("沿用目标分账权限。","Existing book permissions stay unchanged.")}</small>
            : group?.allow_additional_principal && add(n)}
        </fieldset>;
      })}
      {targets.length > 1 && <button className="ghost" type="button" onClick={()=>setTwo(!two)}>
        {two ? t("去掉第二个目标","Remove second destination") : t("再选一个目标","Add another destination")}
      </button>}
    </>;
    case "risk_set": case "risk_disable": case "risk_resume": case "risk_select": return <>
      {action === "risk_select" ? !book && strategy : <>
        {book ? <p>{t("保护范围","Protection scope")} · {book.strategy_id}</p> :
          <label>{t("保护范围","Protection scope")}<select name="scope" value={ownerScope} onChange={e=>setOwnerScope(e.target.value)}>
            <option value="account">{t("账户","Account")}</option><option value="strategy:desk-tickets">Manual</option>
          </select></label>}
        <small>{t("每日亏损上限","Daily loss limit")} · {risk?.daily_loss ?? "—"} {asset} · {t("最大回撤","Maximum drawdown")} · {rate(risk?.drawdown_bps)}</small>
        <p>{t("调整或停用阈值会保留现有保护锁。恢复需另行申请并确认。","Adjusting or disabling a threshold preserves existing locks. Resumption requires a separate request and confirmation.")}</p>
      </>}
      {action !== "risk_resume" && <>
      <label>{t("保护指标","Protection metric")}<select name="metric" onChange={e => setDaily(e.target.value === "daily_loss")}>
        <option value="daily_loss">{t("每日亏损上限","Daily loss limit")}</option><option value="drawdown_bps">{t("最大回撤","Maximum drawdown")}</option>
      </select></label>
      {action === "risk_select" && <small>{t("当前上限","Current limit")} {daily ? risk?.daily_loss ?? "—" : rate(risk?.drawdown_bps)} · {t("仅允许首设或收紧","Initial setup or tightening only")}</small>}
      {action !== "risk_disable" && <label>{t("新阈值","New threshold")} · {daily ? asset : "%"}<input key={String(daily)} name="amount" required inputMode="decimal"/></label>}</>}{reason}</>;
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
