import { useEconomicRefresh } from "../../refresh";
import { AccountActivity, refreshSubmittedOrders, submissionMessage, orderReviewError } from "./OrderActivity";
import { ServiceBalance } from "../AccountBalance";
import { FundingPage } from "./FundingPage";
import { TradingRecords } from "./TradingRecords";
import "./ManualLive.css";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { manualLiveReview, manualLiveConfirm, operatorContract, ticketMarket, type ManualLiveReview, type PersonalAccountStatus } from "../../api";
import type { Language } from "../../i18n";
import { serviceQueryNotice, accountStatusLabel, accountStatusTone, databaseNotice, faultMessage } from "../../personalAccounts";
import { RecoveryLink } from "./ReviewInbox";
import { showServiceCheck } from "../AccountRecovery";
import { ContractManagement } from "./ContractManagement";
import { OrderContractDetail } from "./OrderContractDetail";
import type { OrderContract } from "./accountOrders";
import { AccountStop } from "../AccountStop";
import type { ManualLivePage } from "../../workbenchRoute";
import {
  AgentProposals, StrategyWorkspace, choices, extractMarket, inheritedDraft, labels, needsPaymentCap, orderDraft, suggestedExpiry, ticketSettingFields,
  useTicketSelection, type Values,
} from "./StrategyWorkspace";

export function displayLimit(key: string, value: string | number | null | undefined, source: string | null | undefined,
  row: {source: string; state: string; value: number | string | null} | undefined,
  t: (cn: string, en: string) => string, unit = "") {
  // Absent or inconsistent evidence can never turn a displayed value into "Off".
  if (row && row.source === source && row.value === value && row.state === "DISABLED") {
    if (source === "DEFAULT" || source === "EXPLICIT") {
      if ((key === "price_band_bps" && value === null)
          || (key.endsWith("position_notional") && typeof value === "string" && /^0(?:[.]0+)?$/.test(value)))
        return t("未启用", "Off");
      if (source === "DEFAULT" && ((key === "max_open_orders" && value === Number.MAX_SAFE_INTEGER)
          || (["capital.cap", "max_order_notional", "max_in_flight_notional"].includes(key)
              && value === "999999999999999999.99999999"))) return t("未设额外上限", "No extra limit");
    }
  }
  if (value == null || typeof value === "number" && !Number.isSafeInteger(value)) return t("未知", "Unknown");
  if (row?.state === "UNKNOWN") return t("未知", "Unknown") + " (" + value + ")";
  return String(value) + (unit ? " " + unit : "");
}

function hasBoundPolicy(d: PersonalAccountStatus["ticket_defaults"]) {
  return !!(d?.capital && d.max_order && d.fee_upper_bps != null
    && (d.venue !== "binance" || (d.max_position_notional
      && (d.product !== "PERP" || (d.initial_margin_bps != null && d.maintenance_margin_bps != null)))));
}

export function ManualLive({ language, initialPage, fundingTarget }: { language: Language; initialPage?: ManualLivePage; fundingTarget?: string }) {
  const [page, setPage] = useState<string>(initialPage ?? "order");
  const selection = useTicketSelection();
  const { activeAccount: a, ticketDefaults: d } = selection;
  const account = JSON.stringify([a?.account_id, a?.environment, a?.venue, a?.product, a?.credential_revision]);
  const market = d ? JSON.stringify([d.venue, d.product, d.instrument, d.base, d.quote, d.spot_pair_scope ?? d.spot_pair_review,
    d.capital, d.max_order, d.max_position_notional, d.max_account_position_notional, d.fee_upper_bps,
    d.min_order_notional, d.max_in_flight_notional, d.max_open_orders, d.price_band_bps,
    d.initial_margin_bps, d.maintenance_margin_bps, d.sources, d.limit_evidence, d.claims.map(c => [c.market.id, c.asset_id])]) : null;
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
  const lastDraft = useRef<Values | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [attempted, setAttempted] = useState(false);
  const [confirmedTicket, setConfirmedTicket] = useState<string | false>(false);
  const submitting = useRef("");
  const [orderId, setOrderId] = useState(() => crypto.randomUUID());
  const [grantTarget, setGrantTarget] = useState<string>();
  const [inspect, setInspect] = useState("");
  const [orderTarget, setOrderTarget] = useState<{ target: OrderContract; fromContracts: boolean }>();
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
  const boundPolicy = hasBoundPolicy(ticketDefaults);
  const spotReview = boundPolicy && ticketDefaults?.spot_pair_review === true
    && activeAccount?.service_status === "available" && activeAccount.environment === "LIVE"
    && ticketDefaults.venue === "binance" && ticketDefaults.product === "SPOT";
  const appliedDefaults = useRef<string | null>(null);
  const [recovering, setRecovering] = useState(false);
  const [recoveryNotice, setRecoveryNotice] = useState<{ account: string; text: string; error: boolean } | null>(null);
  const ticket = page === "order", pm = form.product === "PREDICTION_CLAIM";
  const incompleteSpot = ticket && ticketDefaults?.venue === "binance" && ticketDefaults.product === "SPOT" &&
    (!boundPolicy || !ticketDefaults.base || !ticketDefaults.quote ||
      ticketDefaults.instrument !== ticketDefaults.base + ticketDefaults.quote);
  const candidatePaused = ticket && ticketDefaults?.spot_pair_scope && !spotReview &&
    !!form.base && form.base.trim().toUpperCase() !== ticketDefaults.base;
  const disabled = busy || attempted || !!review || incompleteSpot;
  const awaitingOrder = busy && attempted && review?.account_only === false && !review.market_only
    && !review.desk_activation && !review.initial_funding && !review.funding_pending;

  function clear() {
    epoch.current++;
    setReview(undefined);
    setMessage("");
  }

  function chooseProduct(product: string) {
    const venue = product === "PREDICTION_CLAIM" ? "polymarket" : "binance";
    const nativeProduct = product === "PREDICTION_CLAIM" ? "PREDICTION_CLAIM" : product;
    if (selectedAccount?.venue !== venue || selectedAccount.product !== nativeProduct) chooseAccount(null);
  }

  function draftWithDefaults(v: Values, d = ticketDefaults): Values {
    if (!d || !hasBoundPolicy(d)) return v;
    const next: Values = {
      ...inheritedDraft(v), product: d.product, side: v.side ?? "BUY",
      fee_upper_bps: d.fee_upper_bps == null ? "" : String(d.fee_upper_bps),
      expires_at: v.expires_at || suggestedExpiry(),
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
    // Detach only the form. The original attempt and receipt keep their identity.
    epoch.current++;
    setBusy(false);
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
    setRecoveryNotice(null);
    try {
      await operatorContract({ id: accountIdToRecover, operation: "RESUME_ACCOUNT" });
      setRecoveryNotice({ account: accountIdToRecover, error: false, text: t("已核对原账户状态。", "Original account state checked.") });
    } catch (error) {
      setRecoveryNotice({ account: accountIdToRecover, error: true,
        text: databaseNotice((error as { code?: string })?.code, language)
          ?? t("恢复结果未确认，请重新查询本机交易服务状态。", "Recovery result unconfirmed. Check local trading service status again.") });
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
      setForm(({ ticket_cap: _cap, ...v }) => ({
        ...v, side: "BUY", tif: "GTC", quantity: "", price: "", cost: "", total_pusd: "",
        payment_cap: "", market_cap: "", wait: "no", reduce_only: "no", expires_at: suggestedExpiry(), [key]: value,
        ...(key === "market" || key === "lookupId" ? {
          asset_id: "", quoteText: "", tick_size: "", fee_upper_bps: "",
          ...(key === "lookupId" ? { market: "" } : { lookupId: "" }),
        } : {}),
      }));
    } else {
      setForm(v => ({
        ...v, [key]: value,
        ...(key === "wait" || key === "expires_at" ? {} : { wait: "no" }),
        ...(["side", "tif"].includes(key) ? { payment_cap: "", market_cap: "" } : {}),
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
    setForm(({ ticket_cap: _cap, ...v }) => ({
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
    lastDraft.current = form;
    const run = ++epoch.current;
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
        t("账户状态未确认，请先点击「重新查询本机交易服务状态」。", "Account status unconfirmed. Select Check local trading service status."));
      const intent = orderDraft(form, id, zh, boundPolicy);
      const next = await manualLiveReview(intent, chosen, language);
      if (!mounted.current || run !== epoch.current) return;
      if (next.funding_required || next.funding_pending || next.initial_funding || next.account_funded) throw Error(t("订单预览异常。", "Unexpected order preview."));
      if (next.market_only) throw Error(t("行情尚未就绪，订单未提交。请重新检查订单。", "Market not ready. No order submitted. Review again."));
      setReview(next);
    } catch (error) {
      if (mounted.current && run === epoch.current) setMessage(orderReviewError(error, language));
    } finally {
      if (mounted.current && run === epoch.current) setBusy(false);
    }
  }

  // Prepare an idle, complete ticket once. A new form invalidates the old digest.
  useEffect(() => {
    if (!ticket || !boundPolicy || !activeAccount || disabled || candidatePaused || message
        || form === lastDraft.current || activeAccount.service_status !== "available") return;
    try { orderDraft(form, orderId, zh, boundPolicy); } catch { return; }
    const timer = window.setTimeout(() => { if (form !== lastDraft.current) void prepare(); }, 900);
    return () => window.clearTimeout(timer);
  }, [ticket, boundPolicy, activeAccount?.account_id, activeAccount?.service_status, disabled,
      candidatePaused, message, form, orderId, zh]);

  async function confirm() {
    if (!review || busy || attempted || submitting.current === review.id) return;
    submitting.current = review.id;
    if (review.market_only) return;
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
          // This confirmation started with the opening terms. Use the refreshed
          // account policy for the preview, just as for edits and later orders.
          const chosen = activeAccount?.account_id;
          const defaults = queryClient.getQueryData<typeof accountsQuery.data>(["personal-accounts"])?.accounts
            .find(row => row.account_id === chosen && row.credential_revision === activeAccount?.credential_revision)
            ?.ticket_defaults;
          if (!chosen || !defaults || !hasBoundPolicy(defaults) || defaults.product !== form.product
              || (defaults.venue === "binance" && (defaults.base !== form.base?.trim().toUpperCase()
                || defaults.quote !== form.quote?.trim().toUpperCase()))
              || (defaults.venue === "polymarket" && defaults.claims.length === 1 && defaults.claims[0].asset_id !== form.asset_id))
            throw Error(t("请核对账户限额和标的。", "Check the account limits and instrument."));
          const intent = orderDraft(draftWithDefaults(form, defaults), orderId, zh, true);
          const next = await manualLiveReview(intent, chosen, language);
          if (!mounted.current || run !== epoch.current) return;
          if (next.funding_required || next.funding_pending || next.initial_funding || next.account_funded)
            throw Error(t("订单预览异常。", "Unexpected order preview."));
          if (next.market_only) throw Error(t("行情尚未就绪，订单未提交。请重新检查订单。", "Market not ready. No order submitted. Review again."));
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
      setMessage(submissionMessage(reply.status, language));
    } catch (error) {
      const notSubmitted = String(error).includes("PREFLIGHT_NOT_SUBMITTED");
      if (notSubmitted) economic = false;
      if (notSubmitted && receipts.get(account) === confirmation.id) receipts.delete(account);
      if (!mounted.current || run !== epoch.current) return;
      if (notSubmitted) {
        setAttempted(false);
        setReview(undefined);
        setMessage(t("未提交，可直接修改草稿。", "Not submitted. Edit this draft. ") + orderReviewError(error, language).split("PREFLIGHT_NOT_SUBMITTED").pop());
      } else {
        setMessage(String(error) + " · " + t("请核查原回执，勿重复提交", "Check the original receipt. Do not resubmit."));
      }
    } finally {
      if (economic) {
        void refreshEconomic();
        if (activeAccount) void refreshSubmittedOrders(queryClient, activeAccount.account_id);
      }
      if (mounted.current && run === epoch.current) setBusy(false);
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
      : boundPolicy ? form.tif === "MARKET" ? [[t("本单市价单金额上限", "Market order cap"), form.market_cap]] : []
      : [[t("本次预算", "Ticket budget"), form.capital]]),
    ...(form.tif === "GTC" && form.wait === "yes" ? [[t("提交截止（本地时间）", "Submit by (local time)"), form.expires_at]] : []),
  ];
  const sourceName = (source: string | null | undefined) => source === "EXPLICIT" ? t("你明确设置", "Set explicitly")
    : source === "TICKET" ? t("历史订单带入", "Carried from an earlier ticket")
    : source === "DEFAULT" ? t("账户默认", "Account default") : t("来源未知", "Unknown source");
  function limit(key: string, value: string | number | null | undefined, unit = "") {
    return displayLimit(key, value, ticketDefaults?.sources[key], ticketDefaults?.limit_evidence?.[key], t, unit);
  }
  const orderLimits = ticketDefaults ? [
    [t("单笔上限", "Order cap"), limit("max_order_notional", ticketDefaults.max_order), sourceName(ticketDefaults.sources.max_order_notional)],
    ...(ticketDefaults.venue === "binance" ? [
      [t("手动账持仓金额上限", "Manual book position cap"), limit("max_position_notional", ticketDefaults.max_position_notional, ticketDefaults.quote ?? ""), sourceName(ticketDefaults.sources.max_position_notional)],
      [t("全账户持仓金额上限", "Account position cap"), limit("max_account_position_notional", ticketDefaults.max_account_position_notional, ticketDefaults.quote ?? ""), sourceName(ticketDefaults.sources.max_account_position_notional)],
    ] : []),
  ] : [];
  const policyRows = ticketDefaults ? [
    [t("账户资金上限", "Account capital ceiling"), limit("capital.cap", ticketDefaults.capital), sourceName(ticketDefaults.sources["capital.cap"])],
    ...orderLimits,
    [t("在途上限", "In-flight ceiling"), limit("max_in_flight_notional", ticketDefaults.max_in_flight_notional), sourceName(ticketDefaults.sources.max_in_flight_notional)],
    [t("最低订单金额", "Minimum order"), ticketDefaults.min_order_notional ?? "—", sourceName(ticketDefaults.sources.min_order_notional)],
    [t("活动单上限", "Open order limit"), limit("max_open_orders", ticketDefaults.max_open_orders), sourceName(ticketDefaults.sources.max_open_orders)],
    [t("价格带", "Price band"), limit("price_band_bps", ticketDefaults.price_band_bps, "bps"), sourceName(ticketDefaults.sources.price_band_bps)],
    [t("费率上限", "Fee ceiling"), form.fee_upper_bps ? form.fee_upper_bps + " bps" : "—", pm && form.quoteText ? t("来自公开市场", "Public market data") : t("账户绑定的市场参数", "Bound market parameter")],
  ] : [];
  if (boundPolicy && ticketDefaults?.product === "SPOT") {
    for (const [name, value, source] of orderLimits) info.push([name, String(value) + " · " + source]);
  }

  const workspace = {
    language, selection, accountKey: account, activation, receipts,
    onFunding: (strategyId: string) => { setGrantTarget(strategyId); setPage("funding"); },
  };

  return <div className="dealing">
    <section className="panel personal-account-bar" aria-label={t("当前交易账户", "Current trading account")}>
      {accountsQuery.error ? <p role="alert" className="error">{faultMessage(accountsQuery.error)}</p>
        : !accountsQuery.data ? <p className="muted small">{t("正在核对交易账户…", "Checking trading accounts…")}</p>
        : accountRows.length === 0 ? <div className="toolbar">
            <span className="muted small">{t("尚未添加交易账户。回测示例无需账户。", "No trading accounts yet. The sample backtest needs no account.")}</span>
            <a className="link" href="#/settings/accounts">{t("前往交易账户设置", "Open account settings")}</a>
          </div>
        : <>
          <label>{t("交易账户", "Trading account")}<select value={accountId ?? ""} disabled={busy || recovering} onChange={e => chooseAccount(e.target.value || null)}>
            <option value="">{t("按别名选择账户", "Choose an account by alias")}</option>
            {accountRows.map(row => <option key={row.account_id} value={row.account_id}>{row.environment === "LIVE_CONTROLLED" ? t("受控实盘 · ", "Controlled live · ") : ""}{row.alias} · {row.venue === "binance" ? "Binance" : "Polymarket"} · {row.product}</option>)}
          </select></label>
          {activeAccount ? <div className="toolbar">
            <span className="muted small">{activeAccount.venue === "binance" ? "Binance" : "Polymarket"} · {activeAccount.product === "PREDICTION_CLAIM" ? "Prediction" : activeAccount.product} · <strong>{activeAccount.alias}</strong></span>
            <span className={`dot ${accountStatusTone(activeAccount)}`} aria-hidden />
            <strong>{page === "funding" && t("下单状态 · ", "Order status · ")}{accountStatusLabel(activeAccount, language)}</strong>
            {page !== "funding" && activeAccount.product !== "PERP" && activeAccount.environment === "LIVE" &&
              <ServiceBalance account={activeAccount} language={language} />}
            {activeAccount.allowed_actions.includes("resume") ? <button disabled={recovering || busy} onClick={() => void recoverAccount()}>{recovering ? t("正在恢复…", "Connecting…") : t("连接 / 恢复账户", "Connect / restore account")}</button> : null}
            {showServiceCheck(activeAccount) ? <button className="ghost" disabled={accountsQuery.isFetching || busy} onClick={() => void accountsQuery.refetch()}>{t("重新查询本机交易服务状态", "Check local trading service status")}</button> : null}
          </div> : accountRows.length > 0 ? <p className="muted small">{t("按别名选择本次交易使用的账户。", "Choose the account for this trade by alias.")}</p> : null}
          {activeAccount?.database_issue && <p role="alert">{databaseNotice(activeAccount.database_issue, language)}</p>}
          {activeAccount?.service_status === "control_unavailable" && !activeAccount.database_issue ? <p role="alert" className="muted small">{serviceQueryNotice(activeAccount.detail, language)}</p> : null}
          {activeAccount?.service_status === "emergency_stopped" ? <p role="alert" className="muted small">{t("用户紧急停止仍然生效，普通恢复不会解除。", "Your emergency stop remains active. Ordinary recovery does not clear it.")}</p> : null}
          {activeAccount?.service_status === "needs_repair" && activeAccount.detail !== "REINITIALIZE_REQUIRED" ? <p role="alert" className="muted small">{t("已有绑定待修复；未重建账户或重置余额。", "An earlier binding needs repair. No account was rebuilt and balances were not reset.")}</p> : null}
          {recoveryNotice && !recoveryNotice.error && activeAccount && recoveryNotice.account === activeAccount.account_id && <RecoveryLink status={activeAccount} language={language} open={() => {
            setPage("history"); window.location.hash = "#/orders/pending";
          }}/>}
          {ticket && !attempted && receipts.has(account) && <p className="muted small">{t("本账户上次确认编号，请先核对原单状态，勿重复提交", "Previous confirmation on this account. Check its status and do not resubmit")} · <code>{receipts.get(account)}</code></p>}
          {recoveryNotice && recoveryNotice.account === activeAccount?.account_id && activeAccount.service_status !== "needs_review"
            && (!recoveryNotice.error || (activeAccount.allowed_actions.includes("resume") && !activeAccount.database_issue))
            ? <p role={recoveryNotice.error ? "alert" : "status"} className={recoveryNotice.error ? "error" : "ok-text"}>{recoveryNotice.text}</p> : null}
        </>}
      <AccountStop language={language} account={activeAccount} unavailable={accountsQuery.isError} />
    </section>
    <nav className="live-navigation" aria-label={t("交易操作", "Trading actions")}>
      {Object.entries({
        order: t("普通下单", "Order"), funding: t("资金与风控", "Funds & risk"), import: t("导入策略", "Import Strategy"),
        inbox: t("Agent 提案", "Agent proposals"), manage: t("我的合同", "My contracts"), history: t("我的订单", "My orders"),
      }).map(([key, name]) =>
        <button key={key} disabled={busy} aria-pressed={page === key || (page === "records" && key === "manage")} onClick={() => {
          setOrderTarget(undefined);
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
    {page === "funding" && !activeAccount && <section className="panel live-account-prompt">
      <h2>{t("资金与风控", "Funds & risk")}</h2>
      <p className="muted">{t("选择交易账户后，可查看资金与风控设置。", "Select a trading account to view funds and risk settings.")}</p>
    </section>}
    {page === "funding" && activeAccount && <FundingPage language={language} tradingAuthorized={activeAccount.trading_authorized}
      credentialRevision={activeAccount.credential_revision} strategyId={grantTarget ?? fundingTarget} controlled={activeAccount.environment === "LIVE_CONTROLLED"}
      scope={{ environment: "live", account_id: activeAccount.account_id }}
      onActivity={() => setPage("history")} onManage={() => { setInspect(""); setPage("manage"); }} />}
    {page === "history" && <AccountActivity status={activeAccount} language={language} scope={[account, market]} account={activeAccount?.account_id ?? null}
      onContract={target => {
        if (target.account !== activeAccount?.account_id) return;
        setInspect("");
        setOrderTarget({ target, fromContracts: false });
        setPage("manage");
      }} />}
    {page === "records" && <>
      <div className="toolbar">
        <button type="button" className="ghost" onClick={() => setPage("manage")}>{t("← 我的合同", "← My contracts")}</button>
        {!accountId && <span className="muted small">{t("未选交易账户，按记录中的账户查看。", "No trading account selected. Each record shows its own account.")}</span>}
      </div>
      <TradingRecords language={language} mode="LIVE" liveAccount={accountId} />
    </>}
    {page === "manage" && (orderTarget && orderTarget.target.account === activeAccount?.account_id
      ? <OrderContractDetail language={language} target={orderTarget.target} scopeKey={account} accountLabel={activeAccount.alias}
          backToContracts={orderTarget.fromContracts}
          onBack={() => { setOrderTarget(undefined); if (!orderTarget.fromContracts) setPage("history"); }}
          onAll={() => { setOrderTarget(undefined); setInspect(""); }} />
      : <ContractManagement language={language} account={activeAccount?.account_id}
          accountLabel={activeAccount?.alias} scopeKey={account} submitted={inspect || undefined}
          onRecords={() => setPage("records")}
          onContract={target => {
            if (target.account !== activeAccount?.account_id) return;
            setInspect("");
            setOrderTarget({ target, fromContracts: true });
          }} />)}
    {page === "order" && (<div className="deal-grid">
        <section className="panel"><h2>{t("普通下单", "Order ticket")}</h2>
          <fieldset disabled={busy || attempted || incompleteSpot}>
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
              {boundPolicy && form.tif !== "MARKET" && form.ticket_cap !== undefined && field("ticket_cap")}
              {boundPolicy && form.tif === "MARKET" && !pm && !needsPaymentCap(form) && field("market_cap")}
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
                  {ticketSettingFields.map(field)}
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
        <aside className="panel"><h2>{attempted ? t("提交结果", "Submission status") : review?.desk_activation ? t("核对实盘合同", "Review live contract") : review ? t("最终确认", "Confirm details") : t("提交预览", "Preview")}</h2>
          {attempted ? <>
        <p role="status">{message || t("正在提交…", "Waiting for the service receipt…")}</p>
        <details className="submission-receipt"><summary>{t("相关回执", "Receipt details")}</summary>
          <dl>
            <div><dt>{t("确认编号", "Confirmation ID")}</dt><dd><code>{review?.id ?? "—"}</code></dd></div>
            {confirmedTicket && <div><dt>{t("执行编号", "Execution ID")}</dt><dd><code>{confirmedTicket}</code></dd></div>}
          </dl>
          {review?.summary && <pre>{review.summary}</pre>}
        </details>
        {confirmedTicket && <button disabled={busy} onClick={() => {
          clear(); setAttempted(false); setConfirmedTicket(false); setOrderId(crypto.randomUUID());
          setForm(({ ticket_cap: _cap, ...v }) => ({ ...v, price: "", quantity: "", total_pusd: "", cost: "", payment_cap: "", market_cap: "" }));
        }}>{t("同一账户再下一单", "New order on this account")}</button>}
        {awaitingOrder && <p className="muted small">{t("原单仍可能成交，请勿重复提交。新建草稿只用于另一笔订单。", "This order may still fill. Do not resubmit it. Use a new draft only for a separate order.")}</p>}
        <button className="ghost" disabled={busy && !awaitingOrder} onClick={newDraft}>{t("新建草稿", "New draft")}</button>
          </> : review ? <>
            <pre>{review.summary}</pre>
            <p>{review.desk_activation ? t("本次只启动策略，不再划款。策略可使用分账内可交易的收益并提交真实订单。", "Starts trading with the existing book without another transfer. Available gains can fund real orders.")
              : review.account_only ? t("本次仅启用账户", "Account activation only")
              : t("确认将使用真实资金", "Confirmation uses real funds")}</p>
            <button className="deal-primary" disabled={busy || candidatePaused || incompleteSpot} onClick={() => void confirm()}>{review.account_only ? t("确认启用账户", "Enable account") : t("确认并提交", "Confirm and submit")}</button>
            <button disabled={busy} className="ghost" onClick={clear}>{t("返回编辑", "Edit")}</button>
          </> : <>
            <dl>{info.map(([k, v]) => <div key={String(k)}><dt>{String(k)}</dt><dd>{String(v || "—")}</dd></div>)}</dl>
            <p>{t("检查时不会下单。核对摘要后，由你确认提交。请勿粘贴密钥。", "Review sends no order. Confirm after checking the summary. Keep keys out of this form.")}</p>
            <button className="deal-primary" disabled={disabled || candidatePaused} onClick={() => void prepare()}>{t("检查订单", "Review order")}</button>
          </>}
          {!attempted && busy && <p role="status">{t("正在准备行情并核对订单，尚未提交…", "Preparing market data and checking your order. Nothing submitted…")}</p>}
          {!attempted && message && <p role="alert">{message}</p>}
        </aside>
      </div>)}
    <div className="strategy-tab" hidden={page !== "import"}><StrategyWorkspace {...workspace} mode="import" /></div>
    <div className="strategy-tab" hidden={page !== "inbox"}><AgentProposals {...workspace} /></div>
  </div>;
}
