# ADR-0018 · 市场费率归属

[English](0018-market-fees.md)

**费用处理** · 普通订单和持续合同可省略 `fee_upper_bps`，沿用已登记的预留基准。首次设置时，Binance 通过签名查询读取所选账户和标的的佣金，取支持的费率最大值并向上取整至基点。Polymarket 采用市场费率表。预检核对显式合同上限。模拟与回放共用费用计算。发单路径不查询费率。刷新 Polymarket 行情会更新草稿，运行中的账户不会自动替换已登记的预留基准。

[Validation](../../VALIDATION-2.3.1_CN.md)
