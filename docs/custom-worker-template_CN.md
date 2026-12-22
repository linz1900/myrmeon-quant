# 生成现货库存策略

[English](custom-worker-template.md)

币安现货实盘应保留 Reader 的 `binance-spot` 和原有公开行情范围。原生 IOC 模板将执行场所映射为 `binance`。支持带 best_bid 和 best_ask 的快照，也支持带 bids 和 asks 的增量。

其他逻辑使用 `compose_strategy` 的完整程序。Polymarket GTC 买入以 `PLACE_NATIVE` 指定份数和价格。立即买入使用 pUSD 预算。持续合同只发一笔时，开启事件并把决策保存在回调状态中，之后不再输出正数数量。受理与成交是不同状态。

在「导入策略」打开提案或选择 JSON 合同，在「策略组件」选择匹配的 .py 或 .exe 文件。展开「合同详情」可查看 JSON。核对结果方向、划拨、限额与期限后确认。首次授权可选择已登记的 Polymarket 结果。已有授权不会自动扩展到新市场。Windows 的 Python Worker 需要受限进程可启动的独立解释器。

将以下合成示例传给 MCP 的 `compose_strategy`。使用自己的数据时，从 `list_datasets` 复制完整的订单簿绑定。示例摘要对应本地的 [Python 示例](../examples/custom-strategy/inventory_target.py)。若换行符或文件内容不同，请按本地文件原始字节重新计算摘要。

```json
{
  "inventory_target": {
    "strategy_id": "demo",
    "strategy_version": "v1",
    "language": "PYTHON",
    "source_sha256": "458884cb0c42f64817c8b939935fa8cdd059d28404250bc61184a96e0f0b4ea3",
    "entry": "100",
    "exit": "105",
    "size": "1",
    "source_binding": {
      "schema": "myrmeon-source-binding/1",
      "alias": "book",
      "venue": "sim",
      "product": "SPOT",
      "instrument": "BTCUSDT",
      "channel": "BOOK_SNAPSHOT",
      "schema_version": "synthetic-spot/1",
      "required_fields": ["best_bid", "best_ask"],
      "required_depth": 1,
      "freshness_ns": 0,
      "authorized_scope": "data:controlled:read"
    }
  }
}
```

模板使用一个现货订单簿，要求买卖最优价齐全且深度至少为一档。模板自动生成执行范围、订单簿触发条件、空组件计划和两条[原生规则](../examples/custom-strategy/run.py)。第一条调用版本 1 的 `inventory_target`，第二条将其 `target` 输出用于 `TARGET_POSITION_IOC`。示例策略空仓且最优买价不高于入场价时将目标持仓设为 `size`，最优买价达到或超过退出价时将目标设为零。数量和价格使用正十进制字符串，入场价必须低于退出价。

使用[独立 Rust 进程](../examples/custom-strategy/process/src/main.rs)时，将 `language` 设为 `RUST_PROCESS` 并填写可执行文件摘要。使用内置 `RUST` 时，从 `get_strategy_language` 返回的 `rust_strategies` 选择对应摘要。外部摘要用于标识[在本地准备的策略程序](custom-strategies.md)。生成阶段只验证原生请求，不加载或执行策略程序。请勿传入代码、命令、路径或凭据。

示例对外部策略请求回测兼容性。如需模拟交易兼容性，在 `inventory_target` 内增加 `"order_deadline_ns": 2000000000`。复用请求前检查 `ok`、`validation` 和 `request.manifest.mode_compat`。生成请求不授予执行权限。

生成币安现货实盘兼容草案时，请提供匹配的币安订单簿绑定、`native_ioc: true` 和正整数 `order_deadline_ns`。模板根据外部回调语言选择 `python_worker` 或 `rust_worker`。上例的模拟市场不适用。将验证通过的 `request` 作为 `strategy` 传给 `generate_contract` 可另行生成合同草案。生成策略不会部署程序、启用账户或发送订单。

在仓库根目录运行 `python -B tests/test_custom_worker_template.py`。将 `MYRMEON_MCP_REPLAY_BIN` 指向版本匹配的本地回放程序即可运行原生生成检查。未设置该变量时跳过原生检查。
