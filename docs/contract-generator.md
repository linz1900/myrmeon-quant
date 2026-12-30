# Draft a contract with MCP

[简体中文](contract-generator_CN.md)

Call `generate_contract` with research access. This synthetic Spot example checks structure only. Replace the account, market, amounts, ID and expiration for actual use. Keep the ID stable for retries.

~~~json
{
  "account": "mock",
  "expires_at": "2032-01-01T00:00:00Z",
  "market": {"product": "SPOT", "base": "ETH", "quote": "USDT"},
  "limits": {"max_order": "10", "max_position_notional": "20", "capital": "20"},
  "execution_id": "fixture-1",
  "order": {"order_type": "LIMIT", "price": "3", "quantity": "2", "side": "SELL", "time_in_force": "GTC"}
}
~~~

For the same order on an existing registered account, you can replace the
limits object with `{"inherit_account_limits": true}`. The proposal then carries
no separate ticket cap. The desktop checks the registered account before
preview. To limit this ticket further, include an explicit `max_order` alongside
the switch. Binance MARKET tickets always require that finite value. Use
explicit limits for first activation and for continuous strategies.

Use decimal strings. For Polymarket, pass market_id and outcome in market. The tool reads public market terms. For USD-M, specify PERP and both margin rates in basis points. Contract generation does not check current balances, credentials or venue acceptance.

For a continuous strategy, replace order and execution_id with strategy from the exact request returned by `compose_strategy`. Match the execution scope and supply a live-compatible manifest. Cash strategies can use initial_allocation in place of limits.capital. An existing book is reused. See the [Spot worker example](custom-worker-template.md).

To send a draft for review, pass only the returned contract as the contract argument of `propose_contract` with live_proposal access. A user reviews the proposal in the desktop. Generating and delivering a draft never starts a worker or sends an order.
