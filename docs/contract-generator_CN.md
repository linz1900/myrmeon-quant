# 使用 MCP 生成合同草稿

[English](contract-generator.md)

使用 research 权限调用 `generate_contract`。以下模拟现货示例用于检查结构。实际使用时替换账户、市场、金额、编号和有效期。重试时使用同一编号。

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

金额使用十进制字符串。Polymarket 的 market 使用 market_id 和 outcome，工具读取公开市场参数。USD-M 指定 PERP，并以基点提供初始和维持保证金率。生成草稿不检查当前余额、凭据或交易所是否会接受委托。

持续策略使用 `compose_strategy` 返回的完整 request 作为 strategy，去掉 order 和 execution_id。执行范围应一致，清单需支持实盘。现金策略可使用 initial_allocation 代替 limits.capital，已有分账直接复用。参见[现货 Worker 示例](custom-worker-template_CN.md)。

送审时，使用 live_proposal 权限，将返回的 contract 作为 `propose_contract` 的 contract 参数。用户在桌面审核。生成和投递草稿均不会启动 Worker 或发单。
