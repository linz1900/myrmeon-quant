# Myrmeon 2.4.0

[English](VALIDATION-2.4.0.md)

策略结束时订单可能仍在挂单。已确认挂单后没有新成交属正常情况。若结果待核对，请先在交易所查看挂单、成交和历史委托，避免重复提交。空查询不能单独证明撤销。Polymarket 可在 service-status.faults.jsonl 查看回执分类 TIMEOUT、DISCONNECTED、INVALID_RESPONSE、READ_ERROR、NO_RESPONSE_HANDLE 或 HTTP 状态与连接复用标记。网络异常不能单独证明 IP 被拦截。本次未新增全局锁或自动重发。

运行时改动通过 103 项 Polymarket 测试。Windows 子进程检查已确认传递 CREATE_NO_WINDOW。未完成全量回归、闪窗修复的目视确认及最终包实盘验证。
