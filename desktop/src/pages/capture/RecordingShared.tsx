import { useRef } from "react";
import { useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";
import { controlStream, type Action, type Feed, type Stream, type Subscription } from "../../marketOverview";
export type Translate = (zh: string, en: string) => string;

const actions: Record<Action, [string, string]> = {
  CHECK: ["测试连接", "Test connection"], SUBSCRIBE: ["录制时自动连接", "Connects when recording"],
  PAUSE: ["暂停观察", "Pause observation"], RESUME: ["恢复观察", "Resume observation"],
  STOP: ["停止观察", "Stop observation"], RECORD: ["开始录制", "Start recording"],
  STOP_RECORD: ["停止录制", "Stop recording"],
};
const states: Record<string, [string, string]> = {
  TRADE: ["成交", "Trades"], QUOTE: ["报价", "Quotes"], DEPTH: ["盘口", "Order book"],
  MARK: ["标记价格", "Mark"], INDEX: ["指数", "Index"], FUNDING: ["资金费率", "Funding"],
  SPOT: ["现货", "Spot"], PERP: ["永续合约", "Perpetuals"], PREDICTION: ["预测市场", "Prediction"],
  STARTING: ["正在连接", "Connecting"], RECEIVING: ["正在接收", "Receiving"],
  STALE: ["数据已过期", "Stale data"], GAP: ["存在缺口", "Data gap"],
  RECONNECTING: ["正在重连", "Reconnecting"], PAUSED: ["已暂停", "Paused"],
  ERROR: ["连接异常", "Feed error"], STOPPED: ["已停止", "Stopped"],
  CHECKED: ["连接测试通过", "Connection test passed"], NOT_SUBSCRIBED: ["未接收", "Not receiving"],
  SELECT_INSTRUMENT: ["选择标的", "Select an instrument"], SELECT_PERIOD: ["需核验数据区间", "Data range required"],
  COVERAGE_MISSING: ["区间覆盖不足", "Incomplete coverage"], ENGINE_INPUT_REQUIRED: ["缺少引擎可读数据", "Engine input missing"],
  RULES_REQUIRED: ["缺少市场规则", "Missing market rules"], PUBLIC_FEED_UNAVAILABLE: ["暂无公开接口", "Public feed unavailable"],
  PRIVATE_ACCOUNTS_HIDDEN: ["账户信息不可见", "Account details hidden"], ENGINE_UNAVAILABLE: ["引擎不支持", "Engine unavailable"],
  CHECK_FEED: ["检查行情连接", "Check the feed"], IMPORT_DATA: ["导入所需行情", "Import market data"],
  MAP_INPUT: ["核对字段和引擎支持", "Check field mapping and engine support"],
  CONFIGURE_RULES: ["配置市场规则", "Configure market rules"], CHECK_ACCESS: ["检查授权", "Check access"],
  CHECK_ACCOUNT: ["查看账户限制", "Check account restrictions"], ...actions,
};
export function feedLabel(code: string, tr: Translate) {
  return Object.hasOwn(states, code) ? tr(...states[code]) : Object.hasOwn(issues, code) ? tr(...issues[code]) : code;
}

const issues: Record<string, [string, string]> = {
  CAPTURE_CHANGED: ["录制任务已变更，请查看最新列表。", "Recording changed. Review the refreshed list."],
  CAPTURE_WRITE_FAILED: ["录制写入失败，请检查存储空间。", "Recording write failed. Check available storage."],
  INSTRUMENT_INVALID: ["标的格式有误。", "Invalid instrument format."],
  PUBLIC_SOURCE_UNAVAILABLE: ["请检查本机公开行情源配置。", "Check local public feed settings."],
  GAMMA_BINDING_REQUIRED: ["此标的缺少已验证的 Gamma 绑定。", "This instrument needs a verified Gamma binding."],
  PUBLIC_SOURCE_CHANGED: ["行情源已变化，请先停止原有的行情接收和录制。", "The source changed. Stop the old observation and recording first."],
  PUBLIC_FEED_BUSY: ["行情源忙，请刷新后重试。", "The feed is busy. Refresh before retrying."],
  PUBLIC_FEED_NOT_RECEIVING: ["暂未收到有效行情，请检查连接。", "No valid data yet. Check the connection."],
  PUBLIC_CHECK_TIMEOUT: ["连接测试超时，请检查网络。", "Connection test timed out. Check the network."],
  PUBLIC_CHECK_FAILED: ["连接测试失败，请核对标的和网络。", "Connection test failed. Check the instrument and network."],
  PUBLIC_STREAM_INTERRUPTED: ["行情中断，请检查连接。", "Feed interrupted. Check the connection."],
  PUBLIC_HOST_LOST: ["本地接收器失联，请核实已存数据。", "Reader offline. Check the archived data."],
  CAPTURE_LIMIT: ["已达到录制上限，请检查存储空间。", "Recording limit reached. Check available storage."],
};
export function issue(code: unknown, tr: Translate) {
  return typeof code === "string" && Object.hasOwn(issues, code) ? tr(...issues[code])
    : tr("未能确认操作结果。请刷新状态并检查标的和连接。", "Outcome unconfirmed. Refresh and check the instrument and connection.");
}

export function instrumentFormat(id: string) {
  if (id === "adapter:polymarket") return { hint: "pm.…", pattern: /^pm\.[a-f0-9]{64}$/ };
  if (id === "reference:okx-swap") return { hint: "BTC-USDT-SWAP", pattern: /^(?=.{1,48}$)[A-Z0-9]+-[A-Z0-9]+-SWAP$/ };
  if (id === "reference:okx-spot") return { hint: "BTC-USDT", pattern: /^(?=.{1,48}$)(?!.*-SWAP$)[A-Z0-9]+-[A-Z0-9]+$/ };
  if (id.startsWith("local:")) return { hint: "", pattern: /^[a-zA-Z0-9._:/-]{1,128}$/ };
  return { hint: "BTCUSDT", pattern: /^[A-Z0-9]{2,40}$/ };
}

export function Latest({ state, tr }: { state: Subscription; tr: Translate }) {
  const payload = state.latest?.payload;
  if (!payload) return null;
  function number(value: unknown) {
    return (typeof value === "number" || typeof value === "string") && /^-?[0-9.]+(?:[eE][+-]?[0-9]+)?$/.test(String(value))
      ? String(value) : "—";
  }
  function best(levels: unknown) {
    if (!Array.isArray(levels)) return "—";
    return number(Array.isArray(levels[0]) ? levels[0][0] : levels[0]?.price);
  }
  return payload.price != null ? <>
    <dt>{tr("最近成交价 / 数量", "Last price / size")}</dt>
    <dd>{number(payload.price)} / {number(payload.qty)}</dd>
  </> : <>
    <dt>{tr("最近买一 / 卖一", "Last bid / ask")}</dt>
    <dd>{payload.bids ? best(payload.bids) : number(payload.bid)} / {payload.asks ? best(payload.asks) : number(payload.ask)}</dd>
  </>;
}

export function streamKey(stream: Stream) {
  return ["market-subscription", stream.source_id, stream.instrument, [...stream.channels].sort(),
    stream.channels.includes("DEPTH") ? stream.depth : 1];
}

export function useStreamAction(stream: Stream) {
  const client = useQueryClient();
  const submitted = useRef(false);
  const mutationKey = streamKey(stream);
  const busy = useIsMutating({ mutationKey, exact: true }) > 0;
  const change = useMutation({
    mutationKey, retry: false, networkMode: "always",
    mutationFn: ({ action, id }: { action: Action; id?: string }) => controlStream(action, stream, id),
    onSettled: async () => {
      try {
        await client.invalidateQueries({ queryKey: ["market-overview"] });
      } finally {
        submitted.current = false;
      }
    },
  });
  function run(action: Action, id?: string) {
    if (submitted.current || busy || (action === "STOP_RECORD" && !id)) return;
    submitted.current = true;
    change.mutate({ action, id });
  }
  return { busy, run, change };
}

export function verifiedBinding(feed: Feed, instrument: string) {
  const matches = feed.instruments?.filter(row => row.instrument === instrument);
  return matches?.length === 1 ? matches[0] : undefined;
}

export function describeInstrument(feed: Feed, instrument: string) {
  const entry = verifiedBinding(feed, instrument);
  return entry?.question && entry.outcome ? entry.question + " · " + entry.outcome : instrument;
}
