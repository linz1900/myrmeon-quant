import { closedFundingReceipt } from "./strategyMonitor";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import {
  archiveProposal, importStrategyFile, listProposals, manualLiveConfirm, manualLiveReview, readProposal,
  type InitialFundingRequest, type ManualLiveReview,
} from "../../api";
import { useEconomicRefresh } from "../../refresh";
import type { Language } from "../../i18n";
import { faultMessage, usePersonalAccountSelection, usePersonalAccounts } from "../../personalAccounts";
import { ContractManagement, type OperationDraft } from "./ContractManagement";
import { refreshSubmittedOrders, submissionMessage, orderReviewError } from "./OrderActivity";
import "./Funding.css";
import "./StrategyWorkspace.css";

const fields = ["market", "asset_id", "outcome", "tick_size", "fee_upper_bps", "capital", "max_order", "expires_at"] as const;
export type Contract = Record<string, unknown>;
const binanceFields = ["base", "quote", "capital", "max_order", "max_position_notional", "fee_upper_bps", "expires_at"];
const margins = ["initial_margin_bps", "maintenance_margin_bps"];

export function cashContract(doc: Contract) {
  return doc.kind !== "SINGLE_EXECUTION" && !!doc.strategy && (doc.execution as Contract)?.product !== "PERP";
}

export function positiveAmount(amount: string) {
  return /^\d+(?:\.\d+)?$/.test(amount) && /[1-9]/.test(amount);
}

// Sharing is explicitly confirmed by the service, never inferred from an
// absent transfer amount. A transfer review must still match the user's intent.
export function matchesFundingMode(review: ManualLiveReview, intent: Contract) {
  const transfer = intent.initial_allocation !== undefined || intent.position_transfer !== undefined;
  if (review.adds_strategy && (!review.account_funded || review.initial_funding || review.funding_pending)) return false;
  if (review.account_funded === true)
    return cashContract(intent) && !transfer && review.desk_activation === true && !review.account_only;
  return !review.initial_funding || (review.desk_activation === true && transfer);
}

function ContractSummary({review, language}: {review: ManualLiveReview; language: Language}) {
  if (!review.account_funded) return <pre>{review.summary}</pre>;
  // Keep amounts, deadlines and authorizations visible. Only collapse complete
  // digest lines. Do not parse or reconstruct any terms for confirmation.
  const details: string[] = [], terms: string[] = [];
  for (const line of review.summary.split(/\r?\n/)) {
    if (/^(?:(?:Manifest|Program|Config) SHA-256 )?[0-9a-f]{64}$/.test(line)) details.push(line);
    else terms.push(line);
  }
  return <>
    <pre>{terms.join("\n")}</pre>
    {details.length > 0 && <details className="strategy-checksums">
      <summary>{language === "zh" ? "查看合同校验信息" : "Contract verification details"}</summary>
      <pre>{details.join("\n")}</pre>
    </details>}
  </>;
}

type PositionSource = { source: string; quantity: string };

function positionTotal(rows: PositionSource[]) {
  const total = rows.reduce((sum, { quantity }) => {
    const [whole, fraction = ""] = quantity.split(".");
    return sum + BigInt(whole + fraction.padEnd(8, "0"));
  }, 0n).toString().padStart(9, "0");
  return (total.slice(0, -8) + "." + total.slice(-8)).replace(/\.?0+$/, "");
}

function checked(doc: Contract) {
  if (doc.position_transfer !== undefined) {
    const rows = (doc.position_transfer as Contract | null)?.sources;
    if (!cashContract(doc) || doc.initial_allocation !== undefined || !Array.isArray(rows) ||
        !rows.length || rows.some(row => !row || typeof row.source !== "string" || typeof row.quantity !== "string" ||
          !/^\d{1,18}(?:\.\d{1,8})?$/.test(row.quantity) || !positiveAmount(row.quantity)))
      throw Error("持仓划拨信息无效。Invalid position transfer.");
  }
  if (doc.initial_allocation !== undefined && (!cashContract(doc) || typeof doc.initial_allocation !== "string" ||
      !positiveAmount(doc.initial_allocation))) throw Error("首次划拨金额无效。Invalid initial allocation.");
  const limits = doc.limits as Contract | undefined;
  const options = (limits?.ticket_settings ?? doc.ticket_settings) as Contract | undefined;
  if (options?.max_open_orders !== undefined && (typeof options.max_open_orders !== "number" ||
      !Number.isInteger(options.max_open_orders) || options.max_open_orders < 1 || options.max_open_orders > 4096))
    throw Error("Open order limit · 1–4096");
  if (options?.price_band_bps !== undefined && (typeof options.price_band_bps !== "number" ||
      !Number.isInteger(options.price_band_bps) || options.price_band_bps < 0 || options.price_band_bps > 10000))
    throw Error("Price band · 0–10000 bps");
  if (doc.reinvest_bps !== undefined || limits?.reinvest_bps !== undefined ||
      (cashContract(doc) && (doc.capital !== undefined || limits?.capital !== undefined)))
    throw Error("旧合同含本金或复投设置，请重新生成并审核。Regenerate and review the contract without obsolete funding terms.");
  return doc;
}

export function inputFields(doc: Contract) {
  const execution = doc.execution as Contract | undefined;
  const keys = execution?.venue === "binance"
    ? [...binanceFields, ...(execution.product === "PERP" ? margins : [])]
    : fields;
  if (doc.kind === "SINGLE_EXECUTION" && doc.inherit_account_limits === true)
    return keys.filter(k => !["capital", "max_order", "max_position_notional"].includes(k));
  return cashContract(doc) ? keys.filter(k => k !== "capital") : keys;
}

export function complete(doc: Contract, extra: Record<string, string>): Contract {
  checked(doc);
  if (doc.schema) return doc;
  const result = { ...doc };
  const execution = doc.execution as Contract | undefined;
  const binance = execution?.venue === "binance";
  const binding = { ...execution };
  for (const key of inputFields(doc)) {
    const target = binance && (key === "base" || key === "quote" || margins.includes(key)) ? binding : result;
    if (target[key] !== undefined) continue;
    const value = extra[key]?.trim();
    if (binance && key === "fee_upper_bps" && !value) continue;
    if (!value) throw new Error("Required · " + key);
    if (key.endsWith("_bps") && !/^\d{1,5}$/.test(value)) throw new Error("Invalid bps · " + key);
    target[key] = key === "market" ? JSON.parse(value) : key.endsWith("_bps") ? Number(value) : value;
  }
  if (binance) result.execution = binding;
  return result;
}

export function extract(text: string): Contract {
  const reserved = new Set(["privatekey", "apikey", "apisecret", "secret", "secretkey", "passphrase",
    "credential", "credentials", "accesstoken", "signingkey", "password", "mnemonic", "seedphrase",
    "clobcredentials", "apipassphrase"]);
  const value: unknown = JSON.parse(text, (key, item) => {
    if (reserved.has(key.toLowerCase().replace(/[^a-z0-9]/g, ""))) throw new Error("Credentials do not belong in a contract");
    return item;
  });
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Expected contract JSON");
  const doc = value as Contract;
  if (doc.schema === "myrmeon-manual-contract/1") return checked(doc);
  if (typeof doc.schema === "string" && doc.schema.startsWith("myrmeon-manual-contract/")) throw new Error("Unsupported manual contract version");
  const { initial_allocation, position_transfer, ...contract } = doc;
  const source = doc.intent && typeof doc.intent === "object" ? { ...doc.intent as Contract } : { ...contract };
  if (initial_allocation !== undefined) {
    if (source.initial_allocation !== undefined) throw Error("重复的首次划拨金额。Duplicate initial allocation.");
    source.initial_allocation = initial_allocation;
  }
  if (position_transfer !== undefined) {
    if (source.position_transfer !== undefined) throw Error("重复的持仓划拨。Duplicate position transfer.");
    source.position_transfer = position_transfer;
  }
  if (source.kind !== undefined) {
    if (source.kind !== "SINGLE_EXECUTION" && source.kind !== "CONTINUOUS") throw new Error("Unsupported contract kind");
    return checked(source);
  }
  const request = doc.request ?? (doc.manifest && doc.program ? contract : undefined);
  const result: Contract = {};
  if (source.initial_allocation !== undefined) result.initial_allocation = source.initial_allocation;
  if (source.position_transfer !== undefined) result.position_transfer = source.position_transfer;
  for (const name of fields) if (source[name] !== undefined) result[name] = source[name];
  result.kind = "CONTINUOUS";
  result.strategy = source.strategy ?? request;
  if (!result.strategy) throw new Error("Missing strategy manifest and program");
  const scope = (result.strategy as Contract)?.execution_scope as Contract | undefined;
  if (scope?.venue === "binance") {
    if (!["SPOT", "PERP"].includes(String(scope.product)) || !scope.instrument) throw new Error("Unsupported Binance execution scope");
    result.execution = { venue: scope.venue, product: scope.product, instrument: scope.instrument };
    if (source.max_position_notional !== undefined) result.max_position_notional = source.max_position_notional;
  }
  checked({ ...source, ...result });
  if (source.restart_policy_v1 !== undefined) result.restart_policy_v1 = source.restart_policy_v1;
  if (source.wind_down !== undefined) result.wind_down = source.wind_down;
  return result;
}

export type Values = Record<string, string>;
export const labels: Record<string, [string, string]> = {
  base: ["基础资产", "Base asset"], quote: ["计价资产", "Quote asset"], price: ["限价", "Limit price"],
  quantity: ["数量", "Quantity"], cost: ["分配库存的总成本", "Assigned cost basis"],
  payment_cap: ["本单最高支付金额（不含手续费）", "Payment cap excluding fees"],
  market_cap: ["本单市价单金额上限", "Market order cap"], ticket_cap: ["本单上限", "Ticket cap"],
  capital: ["本次预算", "Ticket budget"], max_order: ["本单上限", "Ticket cap"],
  max_position_notional: ["持仓金额上限", "Position cap"], fee_upper_bps: ["费率上限 (bps)", "Fee cap (bps)"],
  initial_margin_bps: ["初始保证金 (bps)", "Initial margin (bps)"], maintenance_margin_bps: ["维持保证金 (bps)", "Maintenance margin (bps)"],
  expires_at: ["授权截止（本地时间）", "Expiry (local time)"], market: ["市场元数据 JSON", "Market metadata JSON"],
  asset_id: ["结果代币 ID", "Outcome token ID"], outcome: ["结果方向", "Outcome"], tick_size: ["最小价格步长", "Price tick"],
  min_order_notional: ["本机最低金额", "Local minimum"], max_open_orders: ["活动单上限", "Open order limit"],
  max_in_flight_notional: ["在途金额上限", "In-flight cap"], price_band_bps: ["价格带（bps，留空默认关闭）", "Price band (bps, off by default)"],
  total_pusd: ["含费预算 (pUSD)", "All-in budget (pUSD)"],
};

export function choices(market: Contract) {
  const list = (v: unknown): string[] => {
    const value = typeof v === "string" ? JSON.parse(v) : v;
    if (!Array.isArray(value) || value.some(x => typeof x !== "string" || !x)) throw Error("Invalid market metadata");
    return value;
  };
  const ids = list(market.positionIds ?? market.clobTokenIds);
  const names = list(market.outcomes);
  if (!ids.length || names.length !== ids.length || new Set(ids).size !== ids.length) throw Error("Ambiguous market");
  return ids.map((id, i) => ({ id, name: names[i] }));
}

const unbounded = "999999999999999999.99999999";
export function needsPaymentCap(v: Values) {
  return v.product === "SPOT" && v.side === "BUY" && v.tif === "MARKET";
}

export const ticketSettingFields = ["min_order_notional", "max_open_orders", "max_in_flight_notional", "price_band_bps"] as const;

export function inheritedDraft(v: Values): Values {
  const next = { ...v };
  // Opening max_order belongs to this order. The account ceiling can be higher.
  if (v.tif === "MARKET") {
    if (!needsPaymentCap(v) && v.max_order && !v.market_cap) next.market_cap = v.max_order;
  } else if (v.max_order && v.max_order.trim() !== unbounded) next.ticket_cap = v.max_order;
  for (const key of ["capital", "max_order", "max_position_notional", ...ticketSettingFields]) delete next[key];
  return next;
}

export function orderDraft(v: Values, id: string, zh = true, bound = false): Contract {
  const get = (key: string) => {
    const value = v[key]?.trim();
    if (!value) throw Error((zh ? "请填写 " : "Required · ") + (labels[key]?.[zh ? 0 : 1] ?? key));
    return value;
  };
  const bps = (key: string) => {
    const value = get(key);
    if (!/^\d{1,5}$/.test(value) || Number(value) > 10000) throw Error(labels[key][zh ? 0 : 1]);
    return Number(value);
  };
  const product = get("product"), pm = product === "PREDICTION_CLAIM";
  const execution: Contract = { product, venue: pm ? "polymarket" : "binance" };
  const limits: Contract = bound ? { inherit_account_limits: true } : { capital: get("capital") };
  if (v.tif === "MARKET" && !pm) {
    const payment = needsPaymentCap(v);
    const key = payment ? "payment_cap" : bound ? "market_cap" : "max_order";
    const cap = get(key);
    if (!/^(0|[1-9][0-9]{0,17})(\.[0-9]{1,8})?$/.test(cap) || !/[1-9]/.test(cap) || cap === unbounded)
      throw Error(labels[key][zh ? 0 : 1] + (zh ? " · 请填写有限正金额，最多 8 位小数" : " · Enter a finite positive amount with up to 8 decimal places"));
    limits.max_order = cap;
  } else if (!bound) {
    limits.max_order = get("max_order");
  } else if (v.ticket_cap !== undefined) {
    limits.max_order = get("ticket_cap");
  }
  if (pm || bound || v.fee_upper_bps?.trim()) limits.fee_upper_bps = bps("fee_upper_bps");
  const settings: Contract = {};
  for (const k of ticketSettingFields) {
    if (v[k] === undefined || (typeof v[k] === "string" && !v[k].trim())) continue;
    if (bound || typeof v[k] !== "string") throw Error(labels[k][zh ? 0 : 1]);
    if (k === "max_open_orders") {
      const count = get(k);
      if (!/^[1-9][0-9]{0,3}$/.test(count) || Number(count) > 4096)
        throw Error(labels[k][zh ? 0 : 1] + " · 1–4096");
      settings[k] = Number(count);
    } else settings[k] = k === "price_band_bps" ? bps(k) : get(k);
  }
  if (Object.keys(settings).length) limits.ticket_settings = settings;
  const order: Contract = !pm && v.tif === "MARKET" ? {} : { price: get("price") };
  if (pm) {
    const market = extractMarket(get("market"));
    const selected = choices(market).find(item => item.id === v.asset_id);
    if (!selected) throw Error(zh ? "请选择市场结果" : "Choose an outcome");
    Object.assign(execution, { market, asset_id: selected.id, outcome: selected.name, tick_size: get("tick_size") });
    const side = v.side || "BUY", size = side === "BUY" && v.tif !== "GTC" ? "total_pusd" : "quantity";
    Object.assign(order, { side, order_type: get("tif"), [size]: get(size) });
  } else {
    const base = get("base").toUpperCase(), quote = get("quote").toUpperCase();
    if (base === quote || ![base, quote].every(asset => /^[A-Z0-9]{1,20}$/.test(asset)))
      throw Error(zh ? "请填写不同的基础资产和计价资产代码" : "Enter distinct base and quote asset codes");
    Object.assign(execution, { base, quote, instrument: base + quote });
    if (!bound) limits.max_position_notional = get("max_position_notional");
    if (product === "PERP") Object.assign(execution, { initial_margin_bps: bps("initial_margin_bps"), maintenance_margin_bps: bps("maintenance_margin_bps") });
    else if (v.side === "SELL" && v.cost?.trim()) execution.inventory = { qty: get("quantity"), cost: get("cost") };
    if (product === "PERP" && v.reduce_only === "yes") order.reduce_only = true;
    if (v.tif === "MARKET") Object.assign(order, { side: get("side"), order_type: "MARKET", quantity: get("quantity") });
    else Object.assign(order, { side: get("side"), order_type: "LIMIT", time_in_force: get("tif"), quantity: get("quantity") });
  }
  const expires_at = new Date(v.tif === "GTC" && v.wait === "yes" ? get("expires_at") : suggestedExpiry()).toISOString().replace(".000Z", "Z");
  return { schema: "myrmeon-manual-contract/1", execution, limits, validity: { expires_at }, single_execution: { id, order, ...(v.tif === "GTC" && v.wait === "yes" ? { wait_policy: "UNTIL_DEADLINE" } : {}) } };
}

export function extractMarket(raw: string): Contract {
  const market = JSON.parse(raw);
  if (!market || Array.isArray(market) || typeof market !== "object") throw Error("Market JSON");
  return market;
}

export function suggestedExpiry(): string {
  const until = new Date(Date.now() + 24 * 60 * 60 * 1000);
  const local = until.getTime() - until.getTimezoneOffset() * 60000;
  return new Date(local).toISOString().slice(0, 16);
}

export function useTicketSelection() {
  const accountsQuery = usePersonalAccounts();
  const accountRows = accountsQuery.data?.accounts ?? [];
  const [accountId, chooseAccount] = usePersonalAccountSelection(accountsQuery.data?.accounts);
  const selectedAccount = accountRows.find(row => row.account_id === accountId);
  const activeAccount = selectedAccount;
  const ticketDefaults = activeAccount?.ticket_defaults;
  return { accountsQuery, accountRows, accountId, chooseAccount, selectedAccount, activeAccount, ticketDefaults };
}

type TicketSelection = ReturnType<typeof useTicketSelection>;

export type ProposalSelection = {
  id: string;
  principal: string;
  origin: string;
  contract: Contract;
};

type WorkspaceProps = {
  language: Language;
  mode: "import" | "proposal";
  proposal?: ProposalSelection;
  onBack?: () => void;
  selection: TicketSelection;
  accountKey: string;
  activation: { current: string | null };
  receipts: Map<string, string>;
  onFunding: (strategyId: string) => void;
};

type AttachmentPhase = "idle" | "verifying" | "verified" | "cancelled" | "mismatch" | "failed";
type Attachment = { phase: AttachmentPhase; filename?: string; digest?: string; language?: string; detail?: string };

function classifyFileError(error: unknown): { phase: "mismatch" | "failed"; detail: string } {
  const detail = faultMessage(error);
  return {
    phase: /SHA-256|digest|size|compiled Windows strategy|original file matching/i.test(detail) ? "mismatch" : "failed",
    detail,
  };
}

export function StrategyWorkspace({
  language, mode, proposal, onBack, selection, accountKey, activation, receipts, onFunding,
}: WorkspaceProps) {
  const zh = language === "zh";
  const t = (cn: string, en: string) => zh ? cn : en;
  const { activeAccount, accountsQuery } = selection;
  const queryClient = useQueryClient();
  const refreshEconomic = useEconomicRefresh();
  const initialText = proposal ? JSON.stringify(proposal.contract, null, 2) : "";
  const initialSource = proposal?.origin ?? "";
  const [text, setText] = useState(initialText);
  const [source, setSource] = useState(initialSource);
  const [extra, setExtra] = useState<Values>({});
  const [review, setReview] = useState<ManualLiveReview>();
  const [funding, setFunding] = useState<InitialFundingRequest>();
  const [allocation, setAllocation] = useState("");
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [attempted, setAttempted] = useState(false);
  const [confirmedRequest, setConfirmedRequest] = useState("");
  const [resumeRunning, setResumeRunning] = useState(false);
  const [attachment, setAttachment] = useState<Attachment>({ phase: "idle" });
  const submitting = useRef("");
  const contractInput = useRef<HTMLInputElement>(null);
  const mounted = useRef(true);
  const epoch = useRef(0);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      epoch.current++;
    };
  }, []);

  let parsed: Contract | undefined, parseError = "";
  if (text.trim()) {
    try { parsed = extract(text); } catch (error) { parseError = String(error); }
  }
  const positions = (parsed?.position_transfer as { sources: PositionSource[] } | undefined)?.sources;
  const binding = parsed?.execution as Contract | undefined;
  const missing = parsed && !parsed.schema ? inputFields(parsed).filter(k =>
    (binding?.venue === "binance" && (k === "base" || k === "quote" || margins.includes(k)) ? binding[k] : parsed![k]) === undefined) : [];
  const strategy = parsed?.strategy as Contract | undefined;
  const cashStrategy = parsed && cashContract(parsed);
  const request = (strategy?.request ?? strategy) as { program?: { rules?: { action?: Contract }[] }; manifest?: Contract } | undefined;
  const strategyId = typeof request?.manifest?.strategy_id === "string" ? request.manifest.strategy_id : undefined;
  const first = request?.program?.rules?.find?.(rule => rule?.action?.kind === "CUSTOM_STRATEGY")?.action;
  const kind = first?.kind === "CUSTOM_STRATEGY" ? String(first.language) : "Calculation Graph";
  const digest = String(first?.source_sha256 ?? "");
  const external = kind === "PYTHON" || kind === "RUST_PROCESS";
  const plan = request?.manifest?.calculation_plan as { instances?: { component_id?: string }[] } | undefined;
  const restartSupported = !external && !(Array.isArray(plan?.instances) &&
    plan.instances.some(node => node?.component_id === "online.candle"));
  const attached = attachment.phase === "verified" && attachment.digest === digest && attachment.language === kind;
  const effectivePhase = attachment.phase === "verified" && !attached ? "idle" : attachment.phase;
  const rawOrder = (parsed?.single_execution as Contract)?.order ?? parsed?.order;
  const declaredAccount = typeof parsed?.account === "string" ? parsed.account : undefined;
  const accountMismatch = !!declaredAccount && declaredAccount !== activeAccount?.account_id;
  const proposalAccount = typeof proposal?.contract.account === "string" ? proposal.contract.account : undefined;
  const editedProposal = mode === "proposal" && text !== initialText;
  const locked = busy || attempted || !!review;

  function invalidate() {
    epoch.current++;
    submitting.current = "";
  }

  function clearOutcome(resetAttempted = true) {
    invalidate();
    setReview(undefined);
    setFunding(undefined);
    setAllocation("");
    setPending(false);
    setMessage("");
    if (resetAttempted) {
      setAttempted(false);
      setConfirmedRequest("");
    }
  }

  function resetDraft() {
    invalidate();
    setResumeRunning(false);
    setText(initialText);
    setSource(initialSource);
    setExtra({});
    setAttachment({ phase: "idle" });
    setReview(undefined);
    setFunding(undefined);
    setAllocation("");
    setPending(false);
    setMessage("");
    setBusy(false);
    setAttempted(false);
    setConfirmedRequest("");
  }

  function changeText(value: string) {
    invalidate();
    setResumeRunning(false);
    setText(value);
    setExtra({});
    if (mode === "import") setSource("");
    setAttachment({ phase: "idle" });
    setReview(undefined);
    setFunding(undefined);
    setAllocation("");
    setPending(false);
    setMessage("");
    setAttempted(false);
    setConfirmedRequest("");
  }

  function changeExtra(key: string, value: string) {
    clearOutcome();
    setExtra(previous => ({ ...previous, [key]: value }));
  }

  async function stage() {
    if (!external || !digest || busy || attempted) return;
    const stageLanguage = kind;
    const stageDigest = digest;
    const run = ++epoch.current;
    setBusy(true);
    setReview(undefined);
    setFunding(undefined);
    setAllocation("");
    setPending(false);
    setMessage("");
    setAttachment({ phase: "verifying" });
    try {
      const result = await importStrategyFile(stageLanguage, stageDigest);
      if (!mounted.current || run !== epoch.current) return;
      if (result.imported === false) {
        setAttachment({ phase: "cancelled" });
      } else if (result.imported === true && result.digest === stageDigest) {
        setAttachment({
          phase: "verified",
          filename: typeof result.filename === "string" && result.filename ? result.filename : undefined,
          digest: stageDigest,
          language: stageLanguage,
        });
      } else {
        setAttachment({ phase: "mismatch", detail: t("文件校验结果不一致。", "The import result did not match this contract.") });
      }
    } catch (error) {
      if (!mounted.current || run !== epoch.current) return;
      setAttachment(classifyFileError(error));
    } finally {
      if (mounted.current && run === epoch.current) setBusy(false);
    }
  }

  function removeAttachment() {
    if (busy || attempted) return;
    setAttachment({ phase: "idle" });
    clearOutcome();
  }

  function field(key: string) {
    const value = extra[key] ?? "";
    return <label key={key} className={key === "market" || key === "expires_at" ? "wide" : ""}>
      {key === "fee_upper_bps" && binding?.venue === "binance"
        ? t("费率上限 (bps，可选)", "Fee cap (bps, optional)") : labels[key]?.[zh ? 0 : 1] ?? key}
      {key === "market" ? <textarea rows={3} value={value} disabled={locked} onChange={e => changeExtra(key, e.target.value)} /> :
        <input type={key === "expires_at" ? "datetime-local" : "text"} value={value} disabled={locked}
          onChange={e => changeExtra(key, e.target.value)} autoComplete="off" />}
    </label>;
  }

  async function prepare() {
    if (busy || attempted) return;
    const run = ++epoch.current;
    setBusy(true);
    setMessage("");
    try {
      const chosen = activeAccount?.account_id;
      if (!chosen) throw Error(accountsQuery.data?.accounts.length
        ? t("请先在页面上方的「交易账户」中按别名选择账户。", "Choose an account by alias in Trading account at the top of this page.")
        : t("尚未找到可选账户，请先核对账户列表。", "No account available. Check the account list first."));
      if (activeAccount.environment !== "LIVE" && activeAccount.environment !== "LIVE_CONTROLLED")
        throw Error(t("此账户不属于实盘环境，请切换账户。", "Choose a live account to review this order."));
      if (activeAccount.service_status === "control_unavailable") throw Error(
        t("账户状态未确认，请先点击「重新查询本机交易服务状态」。", "Account status unconfirmed. Select Check local trading service status."));
      if (!parsed) throw Error(parseError || t("请先选择或粘贴合同", "Select or paste a contract first"));
      if (accountMismatch) throw t(`此草稿属于账户 ${declaredAccount}，请切换账户后再核对。`,
        `This draft belongs to account ${declaredAccount}. Select that account before reviewing.`);
      if (external && !attached) throw t("请先选择并核验与此合同匹配的策略文件。",
        "Select and verify the strategy file before reviewing.");
      const params = { ...extra };
      if (params.expires_at) params.expires_at = new Date(params.expires_at).toISOString().replace(".000Z", "Z");
      const intent = { ...complete(parsed, params) };
      if (strategy && !rawOrder) {
        if (resumeRunning && restartSupported) intent.restart_policy_v1 = "RESUME_IF_RUNNING";
        else delete intent.restart_policy_v1;
      }
      const amount = allocation.trim();
      if (funding && !positiveAmount(amount))
        throw Error(t("请填写大于零的划拨金额。", "Enter a positive transfer amount."));
      if (funding) intent.initial_allocation = amount;
      // An edited proposal is a new desktop draft. The bridge independently
      // verifies the original inbox document before recording provenance.
      const proposalId = mode === "proposal" && proposal && !editedProposal
        && JSON.stringify(intent) === JSON.stringify(proposal.contract) ? proposal.id : undefined;
      const next = await manualLiveReview(intent, chosen, language, proposalId);
      if (!mounted.current || run !== epoch.current) return;
      if (positions && (next.funding_required || !next.initial_funding || !next.desk_activation))
        throw Error(t("未收到持仓划拨预览。请核对交易服务版本。", "No position transfer review was returned. Check the trading service version."));
      if (next.funding_required) {
        setFunding(next);
        setAllocation("");
        return;
      }
      if (next.market_only) throw Error(t("行情尚未就绪，订单未提交。请重新检查订单。", "Market not ready. No order submitted. Review again."));
      if (!matchesFundingMode(next, intent))
        throw Error(t("资金来源与合同不符，请重新核对。", "Funding source does not match the contract. Review it again."));
      if (next.funding_pending && next.initial_funding && next.desk_activation && next.id && next.review_sha256) {
        setFunding(undefined);
        setAllocation("");
        setReview(next);
        setPending(true);
        setAttempted(true);
        setMessage(next.summary);
        return;
      }
      if (next.funding_pending)
        throw Error(t("请重新核对资金回执。", "Check the funding receipt again."));
      setFunding(undefined);
      setAllocation("");
      setReview(next);
    } catch (error) {
      if (mounted.current && run === epoch.current) setMessage(orderReviewError(error, language));
    } finally {
      if (mounted.current && run === epoch.current) setBusy(false);
    }
  }

  const preparedProposal = useRef("");
  useEffect(() => {
    if (mode !== "proposal" || !proposal || editedProposal || !rawOrder || !activeAccount
        || !declaredAccount || accountMismatch || busy || review || attempted || funding || message
        || activeAccount.service_status !== "available") return;
    const key = JSON.stringify([accountKey, initialText]);
    if (preparedProposal.current === key) return;
    const timer = window.setTimeout(() => {
      if (preparedProposal.current === key) return;
      preparedProposal.current = key;
      void prepare();
    }, 0);
    return () => window.clearTimeout(timer);
  }, [mode, !!proposal, editedProposal, !!rawOrder, activeAccount?.service_status,
      declaredAccount, accountMismatch, accountKey, initialText, busy, review, attempted, funding, message]);

  async function confirm() {
    if (!review || review.market_only || busy || (attempted && !pending) || submitting.current === review.id) return;
    const confirmation = review;
    const run = epoch.current;
    submitting.current = confirmation.id;
    receipts.set(accountKey, confirmation.id);
    setConfirmedRequest("");
    setBusy(true);
    setAttempted(true);
    setMessage("");
    let refreshOrders = true;
    try {
      const reply = await manualLiveConfirm(confirmation.id, confirmation.review_sha256);
      refreshOrders = reply.status !== "PERSONAL_ACCOUNT_ENABLED";
      if (!mounted.current || run !== epoch.current) return;
      if (confirmation.initial_funding && ["FUNDING_PENDING", "POSITION_RENEWAL_UNVERIFIED",
          "POSITION_RENEWAL_TIMEOUT"].includes(reply.status)) {
        setPending(true);
        submitting.current = "";
        setMessage(confirmation.account_funded ? t("正在核对授权。请查询原请求，勿重复提交。", "Authorization pending. Check the original request without resubmitting.")
          : positions ? t("尚未核实原请求的回执。请勿重复提交。核对并继续会在划拨成功后启动策略。", "Receipt not verified. Do not resubmit. Continuing will start the strategy once the transfer is confirmed.") : t("正在核对首次划拨。请检查原请求进度，无需再次划款。重新打开页面后可导入原合同并检查进度。",
          "Initial transfer pending. Check the original request without transferring again. If you reopen this page, import and review the same contract to resume."));
        return;
      }
      setPending(false);
      const closed = closedFundingReceipt(reply.status, t);
      if ((reply.status === "FUNDING_REVIEW_REQUIRED" || closed) && confirmation.initial_funding) {
        if (receipts.get(accountKey) === confirmation.id) receipts.delete(accountKey);
        setAttempted(false);
        setReview(undefined);
        submitting.current = "";
        setMessage(closed || (confirmation.account_funded ? t("策略尚未启动，请重新核对合同与资金授权。", "Strategy not started. Review the contract and funding grant again.")
          : positions ? t("策略未启动。请在资金与风控中核对持仓归属。", "Strategy not started. Check your holdings under Funds & risk.") : t("策略尚未启动。请重新核对合同，已划拨的资金会保留在原分账中。",
          "Strategy not started. Review the contract again. Any funds already transferred stay in the existing book.")));
        return;
      }
      if (reply.status === "PERSONAL_ACCOUNT_ENABLED") {
        if (receipts.get(accountKey) === confirmation.id) receipts.delete(accountKey);
        if (!mounted.current || run !== epoch.current) return;
        setAttempted(false);
        setReview(undefined);
        submitting.current = "";
        activation.current = accountKey;
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: ["personal-accounts"] }),
          queryClient.invalidateQueries({ queryKey: ["accounts"] }),
        ]);
        if (!mounted.current || run !== epoch.current) return;
        setMessage(t("账户已启用。请重新检查合同及资金安排。", "Account enabled. Review the contract and funding details again."));
        return;
      }
      setConfirmedRequest(rawOrder && !pending && reply.execution_id ? reply.execution_id : "");
      setMessage(submissionMessage(reply.status, language));
    } catch (error) {
      const notSubmitted = String(error).includes("PREFLIGHT_NOT_SUBMITTED");
      refreshOrders = pending || !notSubmitted;
      if (!mounted.current || run !== epoch.current) return;
      if (confirmation.initial_funding && !notSubmitted) {
        setPending(true);
        submitting.current = "";
      }
      if (!pending && notSubmitted) {
        if (receipts.get(accountKey) === confirmation.id) receipts.delete(accountKey);
        setAttempted(false);
        setReview(undefined);
        setMessage(t("未提交，可直接修改草稿。", "Not submitted. Edit this draft. ") + orderReviewError(error, language).split("PREFLIGHT_NOT_SUBMITTED").pop());
      } else {
        setMessage(String(error) + " · " + t("请核查原回执，勿重复提交", "Check the original receipt. Do not resubmit."));
      }
    } finally {
      void refreshEconomic();
      if (refreshOrders && activeAccount) void refreshSubmittedOrders(queryClient, activeAccount.account_id);
      if (mounted.current && run === epoch.current) setBusy(false);
    }
  }

  const inherited = (parsed?.limits as Contract)?.inherit_account_limits === true || parsed?.inherit_account_limits === true;
  const info: [string, unknown][] = [
    [t("类型", "Type"), rawOrder ? t("单次订单", "Single order") : strategy ? kind : ""],
    [t("标的", "Instrument"), binding?.instrument ?? binding?.outcome ?? parsed?.outcome],
    [positions ? t("接管策略", "Destination strategy") : t("策略", "Strategy"), strategyId],
    ...(positions ? [
      ...positions.map(({ source, quantity }) => [source === "desk-tickets" ? t("手动分账", "Manual") : source, quantity]),
      [t("划拨总量", "Total quantity"), positionTotal(positions)],
      [t("新增现金", "Additional cash"), "0"],
    ] as [string, unknown][] : []),
    ...(!cashStrategy && !inherited ? [[t("预算", "Budget"), (parsed?.limits as Contract)?.capital ?? parsed?.capital ?? extra.capital] as [string, unknown]] : []),
    [t("单笔上限", "Order cap"), (parsed?.limits as Contract)?.max_order ?? parsed?.max_order ??
        (inherited ? t("沿用账户限额", "Account limits apply") : extra.max_order)],
    [t("截止", "Expiry"), (parsed?.validity as Contract)?.expires_at ?? parsed?.expires_at ?? extra.expires_at],
  ];

  const fileName = effectivePhase === "verified" && attached
    ? attachment.filename ?? t("已选择的文件", "Selected file")
    : "";
  const selectFileLabel = kind === "PYTHON" ? t("选择 Python 文件", "Select Python file")
    : t("选择 Rust 可执行文件", "Select Rust executable");
  let fileStatus: ReactNode;
  if (!text.trim()) {
    fileStatus = <span className="strategy-file-status">{t("尚未载入合同", "No contract loaded")}</span>;
  } else if (!external) {
    fileStatus = <span className="strategy-file-status">{parsed ? t("无需文件", "No file required") : t("等待有效合同", "Waiting for a valid contract")}</span>;
  } else if (effectivePhase === "verifying") {
    fileStatus = <span className="strategy-file-status" role="status" aria-busy="true">{t("正在核验文件…", "Verifying file…")}</span>;
  } else if (effectivePhase === "verified") {
    fileStatus = <span className="strategy-file-status verified" role="status">
      <span className="strategy-file-check" aria-hidden="true">✓</span>
      <span className="strategy-file-name">{fileName}</span>
      <span className="badge badge-ok">{t("已核验", "Verified")}</span>
    </span>;
  } else if (effectivePhase === "cancelled") {
    fileStatus = <span className="strategy-file-status" role="status">{t("已取消选择，未附加文件。", "Selection cancelled. No file attached.")}</span>;
  } else if (effectivePhase === "mismatch") {
    fileStatus = <span className="strategy-file-status strategy-file-error" role="alert">
      <strong>{t("文件与合同不匹配。", "This file does not match the contract.")}</strong>
      <span>{t("请选择合同指定的原始文件。", "Select the exact file named by the contract.")}</span>
    </span>;
  } else if (effectivePhase === "failed") {
    fileStatus = <span className="strategy-file-status strategy-file-error" role="alert">
      <strong>{t("无法读取所选文件。", "Could not read the selected file.")}</strong>
      <span>{t("请检查文件是否存在并重试。", "Check that the file is available, then try again.")}</span>
      {attachment.detail && <small>{attachment.detail}</small>}
    </span>;
  } else {
    fileStatus = <span className="strategy-file-status">{t("未选择文件", "No file selected")}</span>;
  }

  const proposalBar = mode === "proposal" && proposal ? <header className="strategy-proposal-bar">
    <button className="ghost" disabled={busy && attempted} onClick={onBack}>{t("← 返回提案列表", "← Back to proposals")}</button>
    <div className="strategy-proposal-context">
      <span className="badge badge-warn">{attempted ? t("Agent 提案 · 提交结果", "Agent proposal · submission status") : t("Agent 提案 · 仅草稿", "Agent proposal · draft only")}</span>
      <span className="muted small">{t("交付不等于执行授权。", "Delivery is not execution authorization.")}</span>
      <span>{t("提案", "Proposal")} <code title={proposal.id}>{proposal.id.slice(0, 12)}</code></span>
      <span>{t("来源", "From")} <bdi>{proposal.principal}</bdi></span>
      <span>{t("账户", "Account")} <strong>{proposalAccount ?? activeAccount?.account_id ?? "—"}</strong></span>
      <span>{t("当前账户", "Selected account")} <strong>{activeAccount?.account_id ?? "—"}</strong></span>
      {editedProposal && <span className="badge">{t("已编辑", "Edited")}</span>}
    </div>
  </header> : null;

  return <div className="strategy-workspace">
    {proposalBar}
    <div className="deal-grid strategy-draft-grid">
      <section className="panel"><h2>{mode === "import" ? t("导入策略", "Import Strategy") : t("核对提案草稿", "Review proposal draft")}</h2>
        <fieldset disabled={busy || attempted}>
          {mode === "import" && <div className="wide strategy-contract-file">
            <strong>{t("策略合同", "Strategy contract")}</strong>
            <input hidden ref={contractInput} type="file" accept=".json" onChange={async event => {
              const input = event.currentTarget;
              const file = input.files?.[0];
              input.value = "";
              if (!file) return;
              if (!/\.json$/i.test(file.name)) {
                setMessage(t("请选择 JSON 合同。组件请在策略组件处选择。", "Choose a JSON contract. Use Strategy component for Python or Rust files."));
                return;
              }
              setBusy(true);
              try {
                if (file.size > 500000) throw Error("500 KB maximum");
                const data = await file.text();
                extract(data);
                if (!mounted.current) return;
                changeText(data);
                setExtra({});
                setMessage("");
              } catch (error) {
                if (mounted.current) setMessage(String(error));
              } finally {
                if (mounted.current) setBusy(false);
              }
            }} />
            <button type="button" className="ghost" disabled={locked} onClick={() => contractInput.current?.click()}>
              {text ? t("更换合同", "Replace contract") : t("选择合同", "Choose contract")}
            </button>
            <small className="muted">JSON</small>
          </div>}
          <div className="wide strategy-file">
            <strong>{t("策略组件", "Strategy component")}</strong>
            <div className="strategy-file-controls">
              {fileStatus}
              {external && digest && effectivePhase !== "verifying" && <>
                {effectivePhase === "verified"
                  ? <>
                    <button type="button" className="ghost" disabled={busy || attempted} onClick={() => void stage()}>{t("更换", "Replace")}</button>
                    <button type="button" className="ghost" disabled={busy || attempted} onClick={removeAttachment}>{t("移除", "Remove")}</button>
                  </>
                  : <button type="button" className="ghost" disabled={busy || attempted} onClick={() => void stage()}>{selectFileLabel}</button>}
              </>}
            </div>
            {external && !digest && <p className="strategy-file-error" role="alert">{t("合同中缺少有效的组件哈希。", "The contract has no valid strategy file hash.")}</p>}
          </div>
          {missing.map(field)}
          {parseError && <p className="wide" role="alert">{parseError}</p>}
        </fieldset>
        <div className="strategy-details">
          <details className="wide">
            <summary>{text ? t("合同与组件详情", "Contract and component details") : t("粘贴合同 JSON", "Paste contract JSON")}</summary>
            {mode === "proposal" && proposal && <>
              <p>{t("完整提案编号", "Full proposal ID")} · <code>{proposal.id}</code></p>
              <p>{t("提案来源", "Proposal source")} · <bdi>{proposal.principal}</bdi></p>
            </>}
            {source && text && <p>{t("提案来源", "Proposal source")} · <bdi>{source}</bdi></p>}
            {external && <p>SHA-256 · <code>{digest || "—"}</code></p>}
            <label>{t("合同 JSON", "Contract JSON")}
              <textarea aria-label="Contract JSON" value={text} rows={6} spellCheck={false} disabled={locked}
                onChange={event => changeText(event.target.value)} />
            </label>
          </details>
        </div>
      </section>
      <aside className="panel"><h2>{attempted ? t("提交结果", "Submission status") : review?.desk_activation ? t("核对实盘合同", "Review live contract") : review ? t("最终确认", "Confirm details") : t("提交预览", "Preview")}</h2>
        {!attempted && strategy && !rawOrder && <>
          {cashStrategy && !positions && !review && !funding && <p className="muted small">{parsed?.initial_allocation !== undefined
            ? t("此合同指定了首次划拨金额。确认前请核对分账及金额。", "This contract specifies an initial transfer. Check the book and amount before confirming.")
            : t("普通新策略直接使用账户可用余额，按订单预占，无需先划本金。已有分账沿用原约定。", "New standard strategies reserve account funds per order. No initial transfer is needed. Existing books retain their terms.")}</p>}
          {restartSupported ? <label className="strategy-resume"><input type="checkbox" checked={resumeRunning} disabled={locked || !!funding}
            onChange={e => setResumeRunning(e.target.checked)} />
            {t("允许服务重启后自动续跑此策略（仅限重启前正在运行且授权仍有效）",
              "Resume after a service restart only if previously running and still authorized")}</label>
            : <p className="muted small">{t("此策略含外部回调或在线模型，服务重启后需单独核对状态。",
              "External callbacks and online models require separate state verification after a restart.")}</p>}
        </>}
        {attempted ? <>
        <p role="status">{message || t("正在提交…", "Waiting for the service receipt…")}</p>
        <details className="submission-receipt"><summary>{t("相关回执", "Receipt details")}</summary>
          <dl>
            <div><dt>{t("确认编号", "Confirmation ID")}</dt><dd><code>{review?.id ?? "—"}</code></dd></div>
            {confirmedRequest && <div><dt>{t("执行编号", "Execution ID")}</dt><dd><code>{confirmedRequest}</code></dd></div>}
          </dl>
          {review?.summary && <pre>{review.summary}</pre>}
        </details>
        {pending && <button className="deal-primary" disabled={busy} onClick={confirm}>
          {review?.account_funded ? t("核对授权并继续启动", "Check authorization and continue activation")
            : t("核对划拨并继续启动", "Check transfer and continue activation")}
        </button>}
        {mode === "import" && <button className="ghost" disabled={busy} onClick={resetDraft}>{t("新建草稿", "New draft")}</button>}
        </> : funding ? <><pre>{funding.summary}</pre>
          {funding.available != null && <p>{t("核对时可划拨", "Transferable at review")} · {funding.available} {funding.asset}</p>}
          <label>{t("首次划拨金额", "Initial transfer amount")} ({funding.asset})
            <input inputMode="decimal" autoComplete="off" disabled={busy} value={allocation}
              onChange={event => { setAllocation(event.target.value); setMessage(""); }} />
          </label>
          <button className="deal-primary" disabled={busy || !allocation.trim()} onClick={() => void prepare()}>
            {t("核对划拨与启动信息", "Review transfer and activation")}
          </button>
          <button disabled={busy} className="ghost" onClick={() => clearOutcome()}>{t("返回编辑", "Edit")}</button>
        </> : review ? <><ContractSummary review={review} language={language}/>
          <p>{positions ? t("确认后将划拨上述持仓并启动实盘策略，不转入现金。", "Confirm to transfer these positions and start live trading. No cash will be transferred.")
            : review.adds_strategy ? t("确认后，本策略将加入上述授权并启动实盘交易。无需划拨本金，每笔订单仍受合同限额和账户风控约束。", "Confirm to add this strategy to the grant above and start live trading. No principal transfer. Contract limits and account risk controls apply to each order.")
            : review.account_funded ? (review.initial_funding
              ? t("确认后将授权并启动实盘策略，直接使用账户可用余额，不划拨本金。每笔订单均受合同限额和账户风控约束。", "Confirm to authorize and start live trading from the available account balance. No principal transfer. Contract limits and account risk controls apply to each order.")
              : t("确认后策略按现有授权使用账户可用余额，启动实盘交易。每笔订单仍受合同限额和账户风控约束。", "Confirm to start live trading from the available account balance under the existing grant. Contract limits and account risk controls apply to each order."))
            : review.initial_funding ? t("确认后将授权策略使用资金、分配额度、划入分账并启动实盘交易。不会自动追加资金。", "This authorizes the strategy to use funds, sets its allocation, transfers funds to its book and starts live trading. No automatic top-ups.")
            : review.desk_activation ? t("本次只启动策略，不再划款。策略可使用分账内可交易的收益并提交真实订单。", "Starts trading with the existing book without another transfer. Available gains can fund real orders.")
            : review.account_only ? t("本次仅启用账户", "Account activation only")
            : t("确认将使用真实资金", "Confirmation uses real funds")}</p>
          <button className="deal-primary" disabled={busy} onClick={() => void confirm()}>
            {review.adds_strategy ? t("确认增补授权并启动", "Add strategy and start trading")
              : review.account_only ? t("确认启用账户", "Enable account")
              : t("确认并提交", "Confirm and submit")}
          </button>
          <button disabled={busy} className="ghost" onClick={() => clearOutcome()}>{t("返回编辑", "Edit")}</button>
        </> : <>
          <dl>{info.map(([key, value], index) => <div key={index}><dt>{String(key)}</dt><dd>{String(value || "—")}</dd></div>)}</dl>
          {accountMismatch && <p role="alert">{t(`此草稿属于账户 ${declaredAccount}，请在上方切换到该账户后再核对。`,
            `This draft belongs to account ${declaredAccount}. Select that account above before reviewing.`)}</p>}
          <p>{t("检查时不会下单。核对摘要后，由你确认提交。请勿粘贴密钥。", "Review sends no order. Confirm after checking the summary. Keep keys out of this form.")}</p>
          <button className="deal-primary" disabled={busy || !!review || accountMismatch} onClick={() => void prepare()}>
            {rawOrder ? t("检查订单", "Review order") : t("检查策略", "Review strategy")}
          </button>
          {strategyId && !positions && !rawOrder && activeAccount?.environment === "LIVE" && ["SPOT", "PREDICTION_CLAIM"].includes(activeAccount.product) &&
            <button className="ghost" disabled={busy} onClick={() => onFunding(strategyId)}>
              {t("查看资金与限额", "View funds and limits")}
            </button>}
        </>}
        {!attempted && busy && <p role="status">{t("正在核对合同信息…", "Checking contract details…")}</p>}
        {!attempted && message && <p role="alert">{/Import the trusted strategy file/i.test(message) ? t("请先选择与合同匹配的策略组件。", "Select the strategy file that matches this contract.")
          : /Strategy size or SHA-256 differs|Strategy digest mismatch/i.test(message) ? t("文件与合同不匹配。", "File mismatch. Choose the file specified in the contract.") : message}</p>}
      </aside>
    </div>
  </div>;
}

type AgentProposalsProps = {
  language: Language;
  selection: TicketSelection;
  accountKey: string;
  activation: { current: string | null };
  receipts: Map<string, string>;
  onFunding: (strategyId: string) => void;
};

export function AgentProposals(props: AgentProposalsProps) {
  const { language, selection, accountKey, activation, receipts, onFunding } = props;
  const zh = language === "zh";
  const t = (cn: string, en: string) => zh ? cn : en;
  const [rows, setRows] = useState<{ id: string; received: number }[]>([]);
  const [loading, setLoading] = useState(true);
  const [opening, setOpening] = useState("");
  const [error, setError] = useState("");
  const [selected, setSelected] = useState<ProposalSelection>();
  const mounted = useRef(true);
  const readSequence = useRef(0);

  async function refresh(showLoading = false) {
    if (showLoading) setLoading(true);
    try {
      const next = await listProposals();
      if (mounted.current) setRows(next);
    } catch (reason) {
      if (mounted.current) setError(faultMessage(reason));
    } finally {
      if (mounted.current && showLoading) setLoading(false);
    }
  }

  useEffect(() => {
    mounted.current = true;
    void refresh(true);
    return () => {
      mounted.current = false;
      readSequence.current++;
    };
  }, []);

  async function open(id: string) {
    if (opening) return;
    const sequence = ++readSequence.current;
    setOpening(id);
    setError("");
    try {
      const draft = await readProposal(id);
      if (!mounted.current || sequence !== readSequence.current) return;
      setSelected({ id, principal: draft.principal, origin: draft.principal + " · " + id.slice(0, 12), contract: draft.contract });
    } catch (reason) {
      if (mounted.current && sequence === readSequence.current) setError(faultMessage(reason));
    } finally {
      if (mounted.current && sequence === readSequence.current) setOpening("");
    }
  }

  async function archive(id: string) {
    if (opening) return;
    setOpening(id);
    setError("");
    try {
      await archiveProposal(id);
      if (!mounted.current) return;
      await refresh();
    } catch (reason) {
      if (mounted.current) setError(faultMessage(reason));
    } finally {
      if (mounted.current) setOpening("");
    }
  }

  function backToList() {
    readSequence.current++;
    setSelected(undefined);
    setOpening("");
    setError("");
    void refresh();
  }

  if (selected) {
    if (selected.contract.schema === "myrmeon-operation-proposal/1") {
      const draft = { ...selected.contract, origin: selected.origin } as unknown as OperationDraft;
      return <ContractManagement key={selected.id} language={language} draft={draft}
        account={selection.activeAccount?.account_id} accountLabel={selection.activeAccount?.alias}
        scopeKey={accountKey} onBack={backToList} />;
    }
    return <StrategyWorkspace key={selected.id} language={language} mode="proposal" proposal={selected}
      onBack={backToList} selection={selection} accountKey={accountKey} activation={activation}
      receipts={receipts} onFunding={onFunding} />;
  }

  return <section className="panel proposal-inbox">
    <div><h2>{t("待确认提案", "Pending proposals")}</h2>
      <button disabled={!!opening} onClick={() => void refresh(true)}>{t("刷新", "Refresh")}</button>
    </div>
    <p>{t("提案仅为草稿，收到提案不会授权执行。请核对后再确认提交。",
      "Proposals are drafts. Receiving one grants no execution authority. Review it before confirming submission.")}</p>
    {error ? <p role="alert">{error}</p> : loading ? <p role="status">{t("读取中…", "Loading…")}</p>
      : !rows.length && <p>{t("暂无待确认提案。", "No pending proposals.")}</p>}
    {rows.map(row => <div className="proposal-row" key={row.id}>
      <div>
        <strong>{t("提案", "Proposal")} <code title={row.id}>{row.id.slice(0, 12)}</code></strong>
        <time>{t("收到时间", "Received")} {new Date(row.received * 1000).toLocaleString()}</time>
      </div>
      <button disabled={!!opening} onClick={() => void open(row.id)}>
        {opening === row.id ? t("正在打开…", "Opening…") : t("打开草稿", "Open draft")}
      </button>
      <button className="ghost" disabled={!!opening} onClick={() => void archive(row.id)}>{t("归档", "Archive")}</button>
    </div>)}
    {rows.length > 0 && <p className="small">{t("归档仅从此列表移除草稿。已提交的单次订单见「我的订单」，持续策略见「我的合同」。",
      "Archiving only removes the draft from this list. Check submitted tickets in My orders and strategies in My contracts.")}</p>}
  </section>;
}
