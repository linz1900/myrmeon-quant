# ADR-0018 · Market fee ownership

[简体中文](0018-market-fees_CN.md)

**Fee handling** · Omit `fee_upper_bps` on a manual ticket or continuous contract to use the registered reserve basis. On first setup Binance reads signed symbol commissions for the selected account and rounds the highest supported rate up to whole basis points. Polymarket uses the market schedule. A supplied contract ceiling is checked during review. Paper and Replay share simulation fee calculations. No fee query runs in the order dispatch path. Refreshing a Polymarket quote updates the draft, not an existing registration. Running accounts do not automatically replace registered reserves.

[Validation](../../VALIDATION-2.3.1.md)
