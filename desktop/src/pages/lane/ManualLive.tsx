import { useEconomicRefresh } from "../../refresh";
import { AccountActivity, activityOptions, RequestOutcome, orderReviewError } from "./OrderActivity";
import { FundingPage } from "./FundingPage";
import { TradingRecords } from "./TradingRecords";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { manualLiveReview, manualLiveConfirm, operatorContract, ticketMarket, type ManualLiveReview } from "../../api";
import type { Language } from "../../i18n";
import { accountStatusLabel, accountStatusTone, databaseNotice, faultMessage, missingEvidenceLabel } from "../../personalAccounts";
import { ContractManagement } from "./ContractManagement";
import type { ManualLivePage } from "../../workbenchRoute";
import {
  AgentProposals, StrategyWorkspace, choices, extractMarket, labels, needsPaymentCap, orderDraft, suggestedExpiry,
  useTicketSelection, type Values,
} from "./StrategyWorkspace";

const unbounded = "999999999999999999.99999999";

export function ManualLive({ language, initialPage, fundingTarget }: { language: Language; initialPage?: ManualLivePage; fundingTarget?: string }) {
  const [page, setPage] = useState<string>(initialPage ?? "order");
  const selection = useTicketSelection();
  const { activeAccount: a, ticketDefaults: d } = selection;
  const account = JSON.stringify([a?.account_id, a?.environment, a?.venue, a?.product, a?.credential_revision]);
  const market = d ? JSON.stringify([d.venue, d.product, d.instrument, d.base, d.quote, d.spot_pair_scope ?? d.spot_pair_review,
    d.capital, d.max_order, d.max_position_notional, d.max_account_position_notional, d.fee_upper_bps,
    d.min_order_notional, d.max_in_flight_notional, d.max_open_orders, d.price_band_bps,
    d.initial_margin_bps, d.maintenance_margin_bps, d.sources, d.claims.map(c => [c.market.id, c.asset_id])]) : null;
  const [previous, setPrevious] = useState({ account, market, revision: 0 });
  const activation = useRef<string | null>(null);
  const ownActivation = previous.market === null && market !== null && activation.current === account;
  const replaced = account !== previous.account || (market !== previous.market && !ownActivation);
  useLayoutEffect(() => { activation.current = null; }, [account, market]);
  const revision = previous.revision + Number(replaced);
  if (account !== previous.account || market !== previous.market) setPrevious({ account, market, revision });
  const receipts = useRef(new Map<string, string>());
  return <ScopedManualLive key={revision} {...{ language, page, setPage, fundingTarget, selection, account, market, activation, receipts: receipts.current }} />;
}

function ScopedManualLive({ language, page, setPage, fundingTarget, selection, account, market, activation, receipts }: {
  language: Language; fundingTarget?: string; page: string; setPage: (page: string) => void; selection: ReturnType<typeof useTicketSelection>;
  account: string; market: string | null; activation: { current: string | null }; receipts: Map<string, string>;
}) {
  const zh = language === "zh";
  const t = (cn: string, en: string) => zh ? cn : en;
  const [form, setForm] = useState<Values>({ product: "SPOT", side: "BUY", tif: "GTC" });
  const [review, setReview] = useState<ManualLiveReview>();
  const [message, setMessage] = useState("");
  const [marketNotice, setMarketNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const [attempted, setAttempted] = useState(false);
  const [confirmedTicket, setConfirmedTicket] = useState<string | false>(false);
  const submitting = useRef("");
  const [orderId, setOrderId] = useState(() => crypto.randomUUID());
  const [grantTarget, setGrantTarget] = useState<string>();
  const [inspect, setInspect] = useState("");
  const queryClient = useQueryClient();
  const refreshEconomic = useEconomicRefresh();
  const { accountsQuery, accountRows, accountId, chooseAccount, selectedAccount, activeAccount, ticketDefaults } = selection;
  const mounted = useRef(true);
  const epoch = useRef(0);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      epoch.current++;
    };
  }, []);
  const boundPolicy = !!(ticketDefaults?.capital && ticketDefaults.max_order && ticketDefaults.fee_upper_bps != null
    && (ticketDefaults.venue !== "binance" || (ticketDefaults.max_position_notional
      && (ticketDefaults.product !== "PERP" || (ticketDefaults.initial_margin_bps != null && ticketDefaults.maintenance_margin_bps != null)))));
  const spotReview = boundPolicy && ticketDefaults?.spot_pair_review === true
    && activeAccount?.service_status === "available" && activeAccount.environment === "LIVE"
    && ticketDefaults.venue === "binance" && ticketDefaults.product === "SPOT";
  const appliedDefaults = useRef<string | null>(null);
  const [recovering, setRecovering] = useState(false);
  const [recoveryNotice, setRecoveryNotice] = useState("");
  const ticket = page === "order", pm = form.product === "PREDICTION_CLAIM";
  const incompleteSpot = ticket && ticketDefaults?.venue === "binance" && ticketDefaults.product === "SPOT" &&
    (!boundPolicy || !ticketDefaults.base || !ticketDefaults.quote ||
      ticketDefaults.instrument !== ticketDefaults.base + ticketDefaults.quote);
  const candidatePaused = ticket && ticketDefaults?.spot_pair_scope && !spotReview &&
    !!form.base && form.base.trim().toUpperCase() !== ticketDefaults.base;
  const disabled = busy || attempted || !!review || incompleteSpot;

  function clear() {
    setMarketNotice("");
    setReview(undefined);
    setMessage("");
  }

  function chooseProduct(product: string) {
    const venue = product === "PREDICTION_CLAIM" ? "polymarket" : "binance";
    const nativeProduct = product === "PREDICTION_CLAIM" ? "PREDICTION_CLAIM" : product;
    if (selectedAccount?.venue !== venue || selectedAccount.product !== nativeProduct) chooseAccount(null);
  }

  function draftWithDefaults(v: Values): Values {
    const d = activeAccount?.ticket_defaults;
    if (!d || !activeAccount || !boundPolicy) return v;
    const next: Values = {
      ...v, product: d.product, side: v.side ?? "BUY",
      capital: d.capital ?? "", max_order: d.max_order ?? "", fee_upper_bps: d.fee_upper_bps == null ? "" : String(d.fee_upper_bps),
      max_position_notional: d.max_position_notional ?? "", expires_at: v.expires_at || suggestedExpiry(),
    };
    if (d.base) next.base = d.base;
    if (d.quote) next.quote = d.quote;
    if (d.product === "PERP") {
      if (d.initial_margin_bps != null) next.initial_margin_bps = String(d.initial_margin_bps);
      if (d.maintenance_margin_bps != null) next.maintenance_margin_bps = String(d.maintenance_margin_bps);
    }
    if (d.venue === "polymarket" && d.claims.length === 1) {
      const claim = d.claims[0];
      next.lookupId = String(claim.market.id ?? "");
      next.market = JSON.stringify(claim.market);
      next.asset_id = claim.asset_id;
      next.outcome = choices(claim.market).find(row => row.id === claim.asset_id)?.name ?? "";
      next.tick_size = claim.tick_size;
      next.fee_upper_bps = String(claim.fee_upper_bps);
      next.quoteText = "";
    }
    if (v.product !== d.product || !v.tif) next.tif = "GTC";
    return next;
  }

  useEffect(() => {
    const d = activeAccount?.ticket_defaults;
    if (!d || !activeAccount || !boundPolicy || appliedDefaults.current === activeAccount.account_id) return;
    appliedDefaults.current = activeAccount.account_id;
    setForm(v => draftWithDefaults(v));
  }, [activeAccount?.account_id, boundPolicy, ticketDefaults]);

  function newDraft() {
    clear();
    setAttempted(false);
    setConfirmedTicket(false);
    submitting.current = "";
    setOrderId(crypto.randomUUID());
    setForm(draftWithDefaults({ product: "SPOT", side: "BUY", tif: "GTC", expires_at: suggestedExpiry() }));
    appliedDefaults.current = activeAccount && boundPolicy ? activeAccount.account_id : null;
  }

  async function recoverAccount() {
    const accountIdToRecover = activeAccount?.account_id;
    if (!accountIdToRecover || recovering) return;
    setRecovering(true);
    setRecoveryNotice("");
    try {
      await operatorContract({ id: accountIdToRecover, operation: "RESUME_ACCOUNT" });
      setRecoveryNotice(t("已核对原账户状态。", "Original account state checked."));
    } catch (error) {
      setRecoveryNotice(faultMessage(error));
    } finally {
      void refreshEconomic();
      setRecovering(false);
    }
  }

  function update(key: string, value: string) {
    clear();
    if (["base", "quote", "market", "asset_id", "lookupId"].includes(key)) {
      setOrderId(crypto.randomUUID());
      if (key === "base" || key === "quote") {
        setForm(v => ({
          ...draftWithDefaults({ product: v.product, base: v.base, quote: v.quote, side: "BUY", tif: "GTC", expires_at: suggestedExpiry() }),
          [key]: value,
        }));
        return;
      }
      setForm(v => ({
        ...v, side: "BUY", tif: "GTC", quantity: "", price: "", cost: "", total_pusd: "",
        payment_cap: "", wait: "no", reduce_only: "no", expires_at: suggestedExpiry(), [key]: value,
        ...(key === "market" || key === "lookupId" ? {
          asset_id: "", quoteText: "", tick_size: "", fee_upper_bps: "",
          ...(key === "lookupId" ? { market: "" } : { lookupId: "" }),
        } : {}),
      }));
    } else {
      setForm(v => ({
        ...v, [key]: value,
        ...(key === "wait" || key === "expires_at" ? {} : { wait: "no" }),
        ...(["side", "tif"].includes(key) ? { payment_cap: "" } : {}),
      }));
    }
  }

  function field(key: string) {
    const value = form[key] ?? "";
    return <label key={key} className={key === "market" || key === "expires_at" ? "wide" : ""}>
      {key === "fee_upper_bps" && !pm
        ? t("费率上限 (bps，可选)", "Fee cap (bps, optional)") : labels[key]?.[zh ? 0 : 1] ?? key}
      {key === "market" ? <textarea rows={3} value={value} onChange={e => update(key, e.target.value)} /> :
        <input type={key === "expires_at" ? "datetime-local" : "text"} value={value}
          onChange={e => update(key, e.target.value)} autoComplete="off" />}
    </label>;
  }

  let outcomes: { name: string; id: string }[] = [];
  let question = "", parseError = "";
  if (ticket && pm && form.market) {
    try {
      const m = extractMarket(form.market);
      outcomes = choices(m);
      question = String(m.question ?? m.slug ?? m.id ?? "");
    } catch {
      parseError = t("请提供包含结果名称与代币 ID 的完整市场 JSON", "Market JSON needs outcome names and token IDs");
    }
  }

  async function lookup(id: string, token = "") {
    clear();
    setOrderId(crypto.randomUUID());
    setBusy(true);
    setForm(v => ({
      ...v, side: "BUY", tif: "GTC", wait: "no", cost: "", expires_at: suggestedExpiry(),
      asset_id: "", quoteText: "", tick_size: "", fee_upper_bps: "", price: "", quantity: "", total_pusd: "",
    }));
    try {
      const data = await ticketMarket(id.trim(), token);
      if (data.market.id !== id.trim() || token !== (data.asset_id ?? "")) throw Error("Market mismatch");
      const market = JSON.stringify(data.market);
      choices(data.market);
      setForm(v => ({
        ...v, market, lookupId: id.trim(), asset_id: token,
        tick_size: data.tick_size ?? "", fee_upper_bps: data.fee_bps ?? "", price: "", quantity: "", total_pusd: "",
        quoteText: token ? [
          t("买一 ", "Bid ") + (data.bids ?? "—"), t("卖一 ", "Ask ") + (data.asks ?? "—"),
          t("最小价格步长 ", "Tick size ") + (data.tick_size ?? "—"),
          t("公开费率 ", "Published fee rate ") + (data.fee_bps == null ? "—" : data.fee_bps + " bps"),
          new Date().toLocaleTimeString(),
        ].join(" · ") : "",
      }));
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  }

  async function prepare(id = orderId) {
    const run = ++epoch.current;
    setMarketNotice("");
    setBusy(true);
    setMessage("");
    try {
      const chosen = activeAccount?.account_id;
      if (!chosen) throw Error(accountRows.length
        ? t("请先在页面上方的「交易账户」中按别名选择账户。", "Choose an account by alias in Trading account at the top of this page.")
        : t("尚未找到可选账户，请先核对账户列表。", "No account available. Check the account list first."));
      if (activeAccount.environment !== "LIVE" && activeAccount.environment !== "LIVE_CONTROLLED")
        throw Error(t("此账户不属于实盘环境，请切换账户。", "Choose a live account to review this order."));
      if (activeAccount?.service_status === "control_unavailable") throw Error(
        t("账户状态未确认，请先在上方点击「重试查询」。", "Account status unconfirmed. Select Retry query above."));
      const intent = orderDraft(form, id, zh, boundPolicy);
      const next = await manualLiveReview(intent, chosen, language);
      if (!mounted.current || run !== epoch.current) return;
      if (next.funding_required) throw Error(t("订单预览异常。", "Unexpected order preview."));
      if (next.funding_pending || next.initial_funding) throw Error(t("订单预览异常。", "Unexpected order preview."));
      setReview(next);
      if (id !== orderId && !next.market_only && !next.account_only)
        setMarketNotice(t("行情已订阅，请核对订单。", "Market data connected. Review your order."));
    } catch (error) {
      if (mounted.current && run === epoch.current) setMessage(orderReviewError(error, language));
    } finally {
      if (mounted.current && run === epoch.current) setBusy(false);
    }
  }

  async function prepareMarket(approval: ManualLiveReview) {
    const run = ++epoch.current;
    setBusy(true);
    setMessage("");
    setMarketNotice("");
    const fresh = crypto.randomUUID();
    setOrderId(fresh);
    setReview(undefined);
    try {
      const reply = await manualLiveConfirm(approval.id, approval.review_sha256);
      if (!mounted.current || run !== epoch.current) return;
      if (reply.market_only !== true) throw Error("MARKET_RESULT_UNVERIFIED");
      if (reply.status === "MARKET_SUBSCRIBED") {
        await prepare(fresh);
        return;
      }
      const labelsForMarket: Record<string, string> = {
        MARKET_CHECKING: t("正在核验交易规则。", "Market checks in progress."),
        MARKET_JOURNAL: t("正在保存市场信息。", "Saving market details."),
        MARKET_PENDING: t("行情准备尚未完成。", "Market preparation pending."),
      };
      if (!Object.hasOwn(labelsForMarket, reply.status)) throw Error("MARKET_RESULT_UNVERIFIED");
      setMarketNotice(labelsForMarket[reply.status] + t("订单尚未提交，请稍后重新检查。", " No order queued or submitted. Review again shortly."));
    } catch (error) {
      if (mounted.current && run === epoch.current)
        setMessage(t("行情准备结果未确认，未提交订单。", "Market preparation unconfirmed. No order queued or submitted.") + " " + String(error));
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  async function confirm() {
    if (!review || busy || attempted || submitting.current === review.id) return;
    submitting.current = review.id;
    setMarketNotice("");
    if (review.market_only === true) {
      await prepareMarket(review);
      return;
    }
    receipts.set(account, review.id);
    setConfirmedTicket(false);
    setBusy(true);
    setAttempted(true);
    setMessage("");
    const confirmation = review;
    const run = epoch.current;
    let economic = true;
    try {
      const reply = await manualLiveConfirm(confirmation.id, confirmation.review_sha256);
      if (!mounted.current || run !== epoch.current) return;
      if (reply.status === "PERSONAL_ACCOUNT_ENABLED") {
        if (receipts.get(account) === confirmation.id) receipts.delete(account);
        if (!mounted.current || run !== epoch.current) return;
        activation.current = account;
        setAttempted(false);
        setReview(undefined);
        submitting.current = "";
        economic = false;
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: ["personal-accounts"] }),
          queryClient.invalidateQueries({ queryKey: ["accounts"] }),
        ]);
        if (!mounted.current || run !== epoch.current) return;
        try {
          const intent = orderDraft(form, orderId, zh, boundPolicy);
          const chosen = activeAccount?.account_id;
          if (!chosen) throw Error("Account reference unavailable");
          const next = await manualLiveReview(intent, chosen, language);
          if (!mounted.current || run !== epoch.current) return;
          if (next.funding_required) throw Error(t("订单预览异常。", "Unexpected order preview."));
          if (next.market_only) {
            setReview(next);
            setMessage("");
            return;
          }
          if (!next.account_only) {
            setReview(next);
            setMessage(t("账户已启用，尚未提交订单。请核对并确认这一笔。", "Account enabled; no order submitted. Review and confirm this order."));
            return;
          }
        } catch (error) {
          if (mounted.current && run === epoch.current)
            setMessage(t("账户已启用，但订单预览未完成；尚未提交。", "Account enabled, but the order preview is incomplete; nothing was submitted. ") + orderReviewError(error, language));
          return;
        }
        setReview(undefined);
        setMessage(t("交易账户已启用，尚未提交订单。请重新预览。", "Account enabled. No order submitted. Preview the order again."));
        return;
      }
      setConfirmedTicket(reply.execution_id ? reply.execution_id : false);
      const label = reply.status === "AWAITING_JOURNAL" || reply.status === "PERSONAL_ORDER_RECEIVED"
        ? t("本机已接收请求", "Request received locally")
        : reply.status === "CONTRACT_COMMITTED"
        ? t("合同已写入账本。请在「我的合同」核对运行状态，在「交易记录」查看成交。", "Contract recorded. Check My contracts for strategy status and Transaction records for fills.")
        : reply.status;
      setMessage([label, reply.execution_id].filter(Boolean).join(" · "));
    } catch (error) {
      if (!mounted.current || run !== epoch.current) return;
      if (String(error).includes("PREFLIGHT_NOT_SUBMITTED")) {
        economic = false;
        if (receipts.get(account) === confirmation.id) receipts.delete(account);
        setAttempted(false);
        setReview(undefined);
        setMessage(t("未提交，可直接修改草稿。", "Not submitted. Edit this draft. ") + orderReviewError(error, language).split("PREFLIGHT_NOT_SUBMITTED").pop());
      } else {
        setMessage(String(error) + " · " + t("请核查原回执，勿重复提交", "Check the original receipt. Do not resubmit."));
      }
    } finally {
      if (economic) {
        void refreshEconomic();
        if (!attempted && !confirmation.market_only && activeAccount) {
          const options = activityOptions(activeAccount.account_id, [account, market]);
          if (mounted.current) void queryClient.prefetchInfiniteQuery({ ...options, staleTime: 0, pages: 1 });
          else void queryClient.invalidateQueries({ queryKey: options.queryKey, exact: true });
        }
      }
      if (mounted.current) setBusy(false);
    }
  }

  const asset = pm ? [question, outcomes.find(x => x.id === form.asset_id)?.name].filter(Boolean).join(" · ")
    : [form.base, form.quote].filter(Boolean).join(" / ").toUpperCase();
  const budget = pm && form.side === "BUY" && form.tif !== "GTC";
  const info = [
    [t("标的", "Instrument"), asset], [t("方向", "Side"), form.side === "BUY" ? t("买入", "Buy") : t("卖出", "Sell")],
    [t("限价", "Price"), form.tif === "MARKET" ? t("市价", "Market") : form.price],
    [budget ? t("含费预算", "Budget") : t("数量", "Quantity"), budget ? form.total_pusd : form.quantity],
    [t("有效方式", "Time in force"), form.tif],
    ...(needsPaymentCap(form) ? [[t("最高支付（不含手续费）", "Payment cap excluding fees"), form.payment_cap]]
      : boundPolicy ? [] : [[t("本次预算", "Ticket budget"), form.capital]]),
    ...(form.tif === "GTC" && form.wait === "yes" ? [[t("提交截止（本地时间）", "Submit by (local time)"), form.expires_at]] : []),
  ];
  const sourceName = (source: string | null | undefined) => source === "EXPLICIT" ? t("你明确设置", "Set explicitly")
    : source === "TICKET" ? t("历史订单带入", "Carried from an earlier ticket")
    : source === "DEFAULT" ? t("账户默认", "Account default") : t("来源未知", "Unknown source");
  const bounded = (value: string | null | undefined) => value === unbounded
    ? t("未设额外本机上限，仅受可用资金与原生风控约束", "No extra local ceiling; funds and native risk controls still apply")
    : value ?? "—";
  const positionAmount = (value: string | null | undefined) => !value ? t("未提供", "Not reported")
    : /^0(?:\.0+)?$/.test(value) ? t("未启用", "Off") : value + " " + (ticketDefaults?.quote ?? "");
  const orderLimits = ticketDefaults ? [
    [t("单笔上限", "Order cap"), bounded(ticketDefaults.max_order), sourceName(ticketDefaults.sources.max_order_notional)],
    ...(ticketDefaults.venue === "binance" ? [
      [t("手动账持仓金额上限", "Manual book position cap"), positionAmount(ticketDefaults.max_position_notional), sourceName(ticketDefaults.sources.max_position_notional)],
      [t("全账户持仓金额上限", "Account position cap"), positionAmount(ticketDefaults.max_account_position_notional), sourceName(ticketDefaults.sources.max_account_position_notional)],
    ] : []),
  ] : [];
  const policyRows = ticketDefaults ? [
    [t("账户资金上限", "Account capital ceiling"), bounded(ticketDefaults.capital), sourceName(ticketDefaults.sources["capital.cap"])],
    ...orderLimits,
    [t("在途上限", "In-flight ceiling"), bounded(ticketDefaults.max_in_flight_notional), sourceName(ticketDefaults.sources.max_in_flight_notional)],
    [t("最低订单金额", "Minimum order"), ticketDefaults.min_order_notional ?? "—", sourceName(ticketDefaults.sources.min_order_notional)],
    [t("活动单上限", "Open order limit"), ticketDefaults.max_open_orders === Number.MAX_SAFE_INTEGER ? t("未设额外上限", "No extra limit") : String(ticketDefaults.max_open_orders ?? "—"), sourceName(ticketDefaults.sources.max_open_orders)],
    [t("价格带", "Price band"), ticketDefaults.price_band_bps == null ? t("未启用", "Off") : `${ticketDefaults.price_band_bps} bps`, sourceName(ticketDefaults.sources.price_band_bps)],
    [t("费率上限", "Fee ceiling"), form.fee_upper_bps ? form.fee_upper_bps + " bps" : "—", pm && form.quoteText ? t("来自公开市场", "Public market data") : t("账户绑定的市场参数", "Bound market parameter")],
  ] : [];
  if (boundPolicy && ticketDefaults?.product === "SPOT") {
    for (const [name, value, source] of orderLimits) info.push([name, String(value) + " · " + source]);
  }

  const workspace = {
    language, selection, accountKey: account, marketKey: market, activation, receipts,
    onHistory: () => setPage("history"),
    onManage: (id?: string) => { setInspect(id ?? ""); setPage("manage"); },
    onFunding: (strategyId: string) => { setGrantTarget(strategyId); setPage("funding"); },
  };

  return <div className="dealing">
    <section className="panel personal-account-bar" aria-label={t("当前交易账户", "Current trading account")}>
      {accountsQuery.error ? <p role="alert" className="error">{faultMessage(accountsQuery.error)}</p>
        : !accountsQuery.data ? <p className="muted small">{t("正在核对交易账户…", "Checking trading accounts…")}</p>
        : accountRows.length === 0 ? <p className="muted small">{t("尚未添加交易账户。请到“设置 → 交易账户”添加。", "No trading account yet. Add one in Settings → Accounts.")}</p>
        : <>
          <label>{t("交易账户", "Trading account")}<select value={accountId ?? ""} disabled={busy || recovering} onChange={e => chooseAccount(e.target.value || null)}>
            <option value="">{t("按别名选择账户", "Choose an account by alias")}</option>
            {accountRows.map(row => <option key={row.account_id} value={row.account_id}>{row.environment === "LIVE_CONTROLLED" ? t("受控实盘 · ", "Controlled live · ") : ""}{row.alias} · {row.venue === "binance" ? "Binance" : "Polymarket"} · {row.product}</option>)}
          </select></label>
          {activeAccount ? <div className="toolbar">
            <span className="muted small">{activeAccount.venue === "binance" ? "Binance" : "Polymarket"} · {activeAccount.product === "PREDICTION_CLAIM" ? "Prediction" : activeAccount.product} · <strong>{activeAccount.alias}</strong></span>
            <span className={`dot ${accountStatusTone(activeAccount)}`} aria-hidden />
            <strong>{page === "funding" && t("下单状态 · ", "Order status · ")}{accountStatusLabel(activeAccount, language)}</strong>
            {activeAccount.allowed_actions.includes("resume") ? <button disabled={recovering || busy} onClick={() => void recoverAccount()}>{recovering ? t("正在恢复…", "Connecting…") : t("连接 / 恢复账户", "Connect / restore account")}</button> : null}
            {activeAccount.service_status === "control_unavailable" ? <button className="ghost" disabled={accountsQuery.isFetching || busy} onClick={() => void accountsQuery.refetch()}>{t("重试查询", "Retry query")}</button> : null}
          </div> : accountRows.length > 0 ? <p className="muted small">{t("请在上方「交易账户」中按别名选择本次交易账户。", "Choose an account by alias in Trading account above.")}</p> : null}
          {activeAccount?.database_issue && <p role="alert">{databaseNotice(activeAccount.database_issue, language)}</p>}
          {activeAccount?.service_status === "control_unavailable" && !activeAccount.database_issue ? <p role="alert" className="muted small">{t("无法确认原账户服务状态，未据此启动任何写入者或恢复。", "The original account service state could not be confirmed. No writer or recovery was started from that result.")}</p> : null}
          {activeAccount?.service_status === "emergency_stopped" ? <p role="alert" className="muted small">{t("用户紧急停止仍然生效，普通恢复不会解除。", "Your emergency stop remains active. Ordinary recovery does not clear it.")}</p> : null}
          {activeAccount?.service_status === "needs_review" ? <p role="alert" className="muted small">{t("需先核对成交或库存；此前不会接受新单。", "Reconcile venue history before placing an order.")} {missingEvidenceLabel(activeAccount.missing_evidence, language)}</p> : null}
          {activeAccount?.service_status === "needs_repair" && activeAccount.detail !== "REINITIALIZE_REQUIRED" ? <p role="alert" className="muted small">{t("已有绑定待修复；未重建账户或重置余额。", "An earlier binding needs repair. No account was rebuilt and balances were not reset.")}</p> : null}
          {ticket && !attempted && receipts.has(account) && <p className="muted small">{t("本账户上次提交，请按原回执核对", "Last submission on this account. Check the original receipt")} · <code>{receipts.get(account)}</code></p>}
          {recoveryNotice ? <p role="alert" className="error">{recoveryNotice}</p> : null}
        </>}
    </section>
    <nav aria-label={t("交易操作", "Trading actions")}>
      {Object.entries({
        order: t("普通下单", "Order"), funding: t("资金与风控", "Funds & risk"), import: t("导入策略", "Import Strategy"),
        inbox: t("Agent 提案", "Agent proposals"), manage: t("我的合同", "My contracts"), history: t("交易记录", "Transaction records"),
      }).map(([key, name]) =>
        <button key={key} disabled={busy} aria-pressed={page === key} onClick={() => {
          if (page === key) return;
          if (page === "order") {
            if (attempted) newDraft();
            else clear();
          }
          if (key === "manage") setInspect("");
          if (key !== "funding") setGrantTarget(undefined);
          setPage(key);
        }}>{name}</button>)}
    </nav>
    {page === "funding" && activeAccount && <FundingPage language={language} tradingAuthorized={activeAccount.trading_authorized}
      strategyId={grantTarget ?? fundingTarget} controlled={activeAccount.environment === "LIVE_CONTROLLED"}
      scope={{ environment: "live", account_id: activeAccount.account_id }}
      onActivity={() => setPage("history")} onManage={() => { setInspect(""); setPage("manage"); }} />}
    {page === "history" && <><AccountActivity language={language} scope={[account, market]} account={activeAccount?.account_id ?? null} /><TradingRecords language={language} mode="LIVE" /></>}
    {page === "manage" && <ContractManagement language={language} account={activeAccount?.account_id}
      accountLabel={activeAccount?.alias} scopeKey={account} submitted={inspect || undefined} />}
    {page === "order" && (attempted
      ? <section className="panel"><h3>{t("提交回执", "Submission receipt")}</h3><p>{review?.id}</p>
        <p role="status">{message || (review?.desk_activation ? t("正在核对合同激活回执…", "Checking the activation receipt…") : t("正在等待服务回执…", "Waiting for the service receipt…"))}</p>
        {confirmedTicket && activeAccount && review && <RequestOutcome receiptId={review.id} imported={false} language={language} account={activeAccount.account_id} scope={[account, market]} requestId={confirmedTicket} />}
        {confirmedTicket ? <button disabled={busy} onClick={() => { newDraft(); setPage("history"); }}>{t("查看原请求", "Check original request")}</button>
          : <button disabled={busy} onClick={() => { setInspect(review?.id ?? ""); setPage("manage"); }}>{t("核查合同状态", "Inspect contract")}</button>}
        {confirmedTicket && <button disabled={busy} onClick={() => {
          clear(); setAttempted(false); setConfirmedTicket(false); setOrderId(crypto.randomUUID());
          setForm(v => ({ ...v, price: "", quantity: "", total_pusd: "", cost: "", payment_cap: "" }));
        }}>{t("同一账户再下一单", "New order on this account")}</button>}
        <button className="ghost" disabled={busy} onClick={newDraft}>{t("新建草稿", "New draft")}</button></section>
      : <div className="deal-grid">
        <section className="panel"><h2>{t("普通下单", "Order ticket")}</h2>
          <fieldset disabled={disabled}>
            {incompleteSpot ? <p className="wide" role="alert">{t("已绑定的现货交易对或账户限额不完整。请核对账户设置后再检查订单。", "Bound spot pair or account limits are incomplete. Check account settings before order review.")}</p> : <>
              {boundPolicy ? pm ? null : <p className="wide"><strong>{ticketDefaults?.product === "PERP" ? "Binance USD-M" : "Binance Spot"} · {ticketDefaults?.instrument ?? ticketDefaults?.base + " / " + ticketDefaults?.quote}</strong><br /><small>{spotReview ? t("账户初始交易对。下方可填写同计价币的候选现货交易对。", "Initial pair. You can propose another spot pair with the same quote asset below.") : t("使用所选账户绑定的市场。要切换场所或产品，请在顶部选择另一账户或到设置添加。", "Uses the market bound to this account. To change venue or product, select another account above or add one in Settings.")}</small></p>
                : <label className="wide">{t("交易市场", "Market")}<select value={form.product} onChange={e => { const product = e.target.value; chooseProduct(product); clear(); setOrderId(crypto.randomUUID()); setForm({ product, side: "BUY", tif: "GTC" }); }}>
                  <option value="SPOT">Binance Spot</option><option value="PERP">Binance USD-M</option><option value="PREDICTION_CLAIM">Polymarket</option></select></label>}
              {pm ? <><label>{t("市场编号", "Market ID")}<input value={form.lookupId ?? ""} inputMode="numeric" onChange={e => update("lookupId", e.target.value)} /></label>
                <button type="button" disabled={!form.lookupId} onClick={() => lookup(form.lookupId)}>{t("读取公开市场", "Load public market")}</button>
                {!boundPolicy && <details className="wide"><summary>{t("手动输入市场元数据（高级）", "Enter market metadata (advanced)")}</summary>{field("market")}</details>}
                {question && <strong className="wide">{question}</strong>}<label>{t("结果方向", "Outcome")}<select value={form.asset_id ?? ""} onChange={e => { const id = e.target.value; if (id && form.lookupId) void lookup(form.lookupId, id); else update("asset_id", id); }}><option value="">{t("选择结果", "Select outcome")}</option>{outcomes.map(o => <option key={o.id} value={o.id}>{o.name}</option>)}</select></label>{!boundPolicy && field("tick_size")}{form.quoteText && form.asset_id && <small className="wide">{form.quoteText}</small>}</>
                : <>{spotReview ? <>{field("base")}
                  <p><strong>{asset}</strong><br /><small>{t("计价币固定。候选交易对须经服务核验规则、归属和行情，完成登记后方可交易。", "Quote asset is fixed. Trading requires service checks of rules, ownership and market data, plus registration.")}</small></p>
                  {form.base && form.base.trim().toUpperCase() !== ticketDefaults.base &&
                    <p className="wide" role="status">{t("候选交易对尚未核验。缺少行情时无法立即提交。仅限价挂单可明确选择等待，仍须通过服务审核。", "Unverified candidate. Immediate submission requires market data. Only a resting limit order can opt into waiting, subject to service review.")}</p>}
                </> : boundPolicy ? <p className="wide"><strong>{form.base?.toUpperCase()} / {form.quote?.toUpperCase()}</strong><br /><small>{candidatePaused ? t("账户尚未就绪。保留候选交易对草稿，暂停审核。", "Account not ready. Candidate draft retained. Review paused.") : t("交易对来自所选账户；要更换市场请选择相应账户。", "The pair comes from the selected account. Choose the matching account to change market.")}</small></p> : <>{field("base")}{field("quote")}</>}</>}<label>{t("方向", "Side")}<select value={form.side} onChange={e => update("side", e.target.value)}><option value="BUY">{t("买入", "Buy")}</option><option value="SELL">{t("卖出", "Sell")}</option></select></label>
              <label>{t("交易方式", "Order type")}<select value={form.tif} onChange={e => update("tif", e.target.value)}>{(pm ? ["FAK", "FOK", "GTC"] : ["MARKET", "GTC", "IOC", "FOK"]).map(k => <option key={k} value={k}>{k === "MARKET" ? t("市价", "Market") : k === "GTC" ? t("限价挂单", "Resting limit") : t("立即成交", "Immediate")} · {k}</option>)}</select></label>
              <small className="wide">{form.tif === "MARKET" ? t("按市场流动性成交，不指定限价，可能有滑点。", "No limit price. Slippage possible.") : form.tif === "GTC" ? t("未成交部分持续挂单，直到成交或撤销。", "Any unfilled quantity stays open until filled or canceled.") : form.tif === "FOK" ? t("按限价或更优价格全部成交，否则取消。", "Fill in full at limit or better, otherwise cancel.") : t("按限价或更优价格立即成交，未成交部分取消。", "Fill immediately at limit or better. Cancel remainder.")}</small>
            {form.tif !== "MARKET" && field("price")}{field(budget ? "total_pusd" : "quantity")}
              {needsPaymentCap(form) && <>{field("payment_cap")}<small>{t("按指定数量买入。最高支付金额以计价资产填写，手续费另计。", "Buy the specified quantity. Enter the maximum spend in quote currency. Fees are reserved separately.")} {form.quote?.toUpperCase()}</small></>}
              {form.product === "PERP" && <label>{t("仓位控制", "Exposure")}<select value={form.reduce_only ?? "no"} onChange={e => update("reduce_only", e.target.value)}><option value="no">{t("允许开仓", "Allow opening")}</option><option value="yes">{t("只减仓", "Reduce only")}</option></select></label>}
              {form.product === "SPOT" && form.side === "SELL" && <>{field("cost")}<small>{t("首次导入库存需填写成本。卖出后续订单分账中的持仓请留空。", "Enter cost for initial inventory only. Leave blank to sell from the existing ticket book.")}</small></>}
              <h3 className="wide">{boundPolicy ? t("本账户限额（只读）", "This account's limits (read-only)") : t("资金与限额", "Funding and limits")}</h3>
              {boundPolicy ? <>
                <dl className="rows wide">{policyRows.map(([k, v, s]) => <div key={String(k)}><dt>{String(k)}</dt><dd><strong>{String(v)}</strong><br /><small className="muted">{String(s)}</small></dd></div>)}</dl>
                <p className="wide muted small">{t("普通订单沿用以上已保存的账户设置，不需要重复填写，也不会因这一单改变。显式限额原样保留；价格带留空即关闭。交易所规则仍生效。", "Ordinary orders reuse the saved account settings above. They are not asked again and are not changed by this order. Explicit limits stay exactly as recorded; an empty price band is off. Venue rules still apply.")}</p>
              </> : <>
                {field("capital")}{!needsPaymentCap(form) && field("max_order")}{!pm && field("max_position_notional")}{field("fee_upper_bps")}
                {form.product === "PERP" && ["initial_margin_bps", "maintenance_margin_bps"].map(field)}
                <details className="wide"><summary>{t("首次启用时的可选限额", "Optional limits for first activation")}</summary>
                  <small>{t("只有你在首次启用交易账户时明确填写，才设置本机最低金额、活动单、在途或价格带；留空表示不额外设置，不会填入零、无穷或猜测的费率。价格带留空就是关闭，不存在默认 500 bps。交易所规则仍生效。", "Only values you explicitly enter during first activation set local minimums, open-order, in-flight or price-band limits. Blank means no extra local setting; no zero, infinity or guessed fee is substituted. A blank price band is off, not a default 500 bps. Venue rules still apply.")}</small>
                  {["min_order_notional", "max_open_orders", "max_in_flight_notional", "price_band_bps"].map(field)}
                </details>
              </>}
              {form.tif === "GTC" && <label className="wide" style={{ display: "flex", flexDirection: "row", alignItems: "center", gap: 8 }}>
                <input type="checkbox" style={{ width: 16, height: 16, minHeight: 16, minWidth: 16, padding: 0, flex: "0 0 16px", margin: 0 }} checked={form.wait === "yes"} onChange={e => update("wait", e.target.checked ? "yes" : "no")} />
                {t("允许延迟提交", "Allow delayed submission")}
              </label>}
              {form.tif === "GTC" && form.wait === "yes" && field("expires_at")}
            </>}
            {parseError && <p className="wide" role="alert">{parseError}</p>}
          </fieldset></section>
        <aside className="panel"><h2>{review?.desk_activation ? t("核对实盘合同", "Review live contract") : review ? t("最终确认", "Confirm details") : t("提交预览", "Preview")}</h2>
          {review ? <>
            <pre>{review.summary}</pre>
            <p>{review.desk_activation ? t("本次只启动策略，不再划款。策略可使用分账内可交易的收益并提交真实订单。", "Starts trading with the existing book without another transfer. Available gains can fund real orders.")
              : review.market_only ? t("仅准备行情，不会排队或提交订单。下单前须另行审核和确认。", "Prepare market data only. No order will be queued or submitted. Trading requires a separate review and confirmation.")
              : review.account_only ? t("本次仅启用账户", "Account activation only")
              : t("确认将使用真实资金", "Confirmation uses real funds")}</p>
            <button className="deal-primary" disabled={busy || candidatePaused || incompleteSpot} onClick={() => void confirm()}>{review.market_only ? t("确认准备行情", "Prepare market data") : review.account_only ? t("确认启用账户", "Enable account") : t("确认并提交", "Confirm and submit")}</button>
            <button disabled={busy} className="ghost" onClick={clear}>{t("返回编辑", "Edit")}</button>
          </> : <>
            <dl>{info.map(([k, v]) => <div key={String(k)}><dt>{String(k)}</dt><dd>{String(v || "—")}</dd></div>)}</dl>
            <p>{t("检查时不会下单。核对摘要后，由你确认提交。请勿粘贴密钥。", "Review sends no order. Confirm after checking the summary. Keep keys out of this form.")}</p>
            <button className="deal-primary" disabled={disabled || candidatePaused} onClick={() => void prepare()}>{t("检查订单", "Review order")}</button>
          </>}
          {busy && <p role="status">{t("正在核对订单信息…", "Checking order details…")}</p>}
          {marketNotice && <p role="status">{marketNotice}</p>}
          {message && <p role="alert">{message}</p>}
        </aside>
      </div>)}
    <div className="strategy-tab" hidden={page !== "import"}><StrategyWorkspace {...workspace} mode="import" /></div>
    <div className="strategy-tab" hidden={page !== "inbox"}><AgentProposals {...workspace} /></div>
  </div>;
}
