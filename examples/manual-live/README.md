# Manual contract samples

## Required before proposing an order / 推送订单前必读

Before every order proposal, read this section in the current program root and match the venue, product and order type. Use the current user's instructions and verified market metadata. Never push the synthetic values below. If essential terms are missing or conflict, ask before delivery.

1. 核对市场、结果方向、买卖、订单类型、价格、数量单位和有效期。核对价格步长、费率上限及资金范围。不得从旧单继承金额、限价、账户或有效期。用户没有授权更改账户风控时，不填 ticket_settings。
2. 普通单用 myrmeon-manual-contract/1 和 single_execution。新意图使用唯一 id，修改内容后重新预览。策略使用 strategy，不能与 single_execution 同时填写。账户字段仅引用已有账户，禁止写入密钥。
3. 调用 propose_contract 时只传 {"contract": <完整合同对象>}。下方 JSON 是内层对象。不要把说明、Markdown、字符串化 JSON 或 MCP 外层包装粘贴进合同。
4. 回执为 DELIVERED 且 execution_authorized=false 时，返回提案 ID 和“已送达，待本人确认”。送达不代表预审通过、已下单或成交。结果不明先核对原提案，禁止盲目重推。

| Venue and type | Order fields and units |
| --- | --- |
| Polymarket GTC BUY / SELL | side, order_type, price, quantity (shares) |
| Polymarket FAK / FOK BUY | side, order_type, price, total_pusd (fee-inclusive budget) |
| Polymarket FAK / FOK SELL | side, order_type, price, quantity (shares) |
| Binance SPOT / PERP LIMIT GTC | side, order_type=LIMIT, time_in_force=GTC, price, quantity. Use the matching Binance execution binding and limits below. |

Polymarket 价格用每份 pUSD 的十进制字符串，例如 40¢ 写成 "0.40"。核对 outcome 对应的 positionIds 与 asset_id。禁止同时填写 quantity 和 total_pusd，禁止擅自把固定份数改成预算。即时买入参见 [FAK 样本](polymarket-single.synthetic.json)。

### Polymarket GTC synthetic example / 合成挂单示例

```json
{
  "schema": "myrmeon-manual-contract/1",
  "execution": {
    "venue": "polymarket",
    "product": "PREDICTION_CLAIM",
    "market": {
      "version": "v2",
      "id": "101",
      "conditionId": "0x0000000000000000000000000000000000000000000000000000000000000200",
      "positionIds": [
        "512",
        "513"
      ],
      "negRisk": false,
      "outcomes": "[\"Yes\",\"No\"]"
    },
    "asset_id": "512",
    "outcome": "Yes",
    "tick_size": "0.01"
  },
  "limits": {
    "capital": "15",
    "max_order": "10",
    "fee_upper_bps": 100
  },
  "validity": {
    "expires_at": "2031-01-01T01:00:00+08:00"
  },
  "single_execution": {
    "id": "synthetic-gtc-example",
    "order": {
      "side": "BUY",
      "order_type": "GTC",
      "price": "0.40",
      "quantity": "10"
    }
  }
}
```

For a Binance single order, use the execution binding from the [Spot](binance-spot-exit.synthetic.json) or [PERP](binance-perp-exit.synthetic.json) example. Replace strategy and wind_down with single_execution. For first activation, both ticket types require a separately reviewed `capital` budget under limits. On an existing account use `limits.inherit_account_limits` set to true and omit capital, position limits and ticket settings. An inherited limit order may omit `max_order`. All Binance MARKET tickets still require an explicit finite order cap. Verify inventory and margin inputs independently. Never copy mock inventory. For other order types consult the current venue adapter before proposing.

## Account cash for continuous strategies in development

For a new ordinary cash strategy, omit `initial_allocation`. The desktop shows the grant and order limits before activation. Orders reserve eligible cash when admitted. See [Funds & risk](../../docs/desktop-funding.md#start-a-cash-strategy) for multiple strategies and existing grants. The following example intentionally requests a dedicated allocation.

## First allocation for a continuous cash strategy

Use the [machine-readable first allocation example](binance-spot-first.synthetic.json) as the inner object of the single argument `{"contract": <object>}` to `propose_contract`. The mock account and expired deadline are deliberate. Never submit these values. The example reuses the [exit-only strategy](binance-spot-exit.synthetic.json) so the sole difference is the allocation. A new book has no ETH to sell. For an opening trade, compose and validate the intended entry and exit rules first.

| Field in the example | How to prepare the proposal |
| --- | --- |
| `account` and `execution` | Select the user's existing account and verify venue, product, instrument and currency. Never include credentials. |
| `initial_allocation` | Write the user's total once as a positive decimal string beside `strategy`. Here `"100.00"` means 100 USDT in Spot quote currency. Use pUSD for Polymarket. Omit it for account cash or to reuse a funded book. Never infer it from trading limits. |
| `limits` | The 50 USDT order ceiling, 90 USDT position ceiling and 20 bps fee ceiling serve different purposes. Omit `capital`, `opening_budget` and `reinvest_bps`. Opening tickets and USD-M strategies require `limits.capital` and exclude `initial_allocation`. |
| `strategy` and `wind_down` | Preserve the exact validated request. Review exit behavior separately. Keep the allocation outside both objects. |
| `validity.expires_at` | Supply the agreed deadline with timezone. A new funding task expires at the same time. |

Delivery only puts the draft in Agent proposals. Report the proposal ID and pending confirmation when the receipt says `DELIVERED` and `execution_authorized=false`. Verify the desktop preview before the user confirms the total once.

- With an existing book, reuse its available funds and ignore the suggestion. Available gains remain usable under account risk limits. No top-up or loss replacement occurs.
- For a new book, an existing scoped grant keeps its limits. If no grant exists, the confirmation can create one task for this strategy alone, capped at the confirmed amount, with no rotation or top-up. Delivery and preview cannot fund a book.

For continuous strategies see [the synthetic rule builder](../custom-strategy/contract.py)
and the [operator contract guide](../../docs/manual-live.md). The account reference
selects an existing account. Never paste credentials into these documents.

polymarket-single.synthetic.json is a synthetic fixture for the candidate
manual-contract/1 interface. It uses fabricated market identifiers, amounts and
an expiry chosen for regression testing. It is not a real trading instruction,
default order size or valid venue market. Do not submit it to a real account.

Paste it to inspect field recognition. The isolated regression substitutes a
synthetic account and uses real native validators. To create an actual contract,
use the user-selected market metadata, account scope, financial limits and
expiry. For a continuous cash strategy, omit limits.capital and replace single_execution with strategy containing
the exact compose_strategy validation request. Keep that request unchanged after
validation. The user's manual confirmation is performed in the private workbench.

The [Spot](binance-spot-exit.synthetic.json) and
[USD-M](binance-perp-exit.synthetic.json) samples are expired by design.
They illustrate wind_down and the native EXIT_REQUESTED predicate. Spot
uses inventory already owned by the strategy book. One-way USD-M chooses the reduction side from the
signed position. Both examples only reduce. A fresh flat perpetual account
has nothing to close. A strategy that also opens positions needs its own
reviewed entry rules and a newly composed request.

See the [schema](../../docs/manual-live-contract.schema.json) and
[cancellation and retirement controls](../../docs/wind-down-design.md).
