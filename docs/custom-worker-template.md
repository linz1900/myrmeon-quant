# Compose a Spot inventory worker

[简体中文](custom-worker-template_CN.md)

For a Binance Spot live order, keep the Reader venue `binance-spot` and its public scope. The native IOC template maps execution to `binance`. Both book snapshots with best_bid and best_ask and book deltas with bids and asks are supported.

Use the full `compose_strategy` program for other logic. In a Polymarket GTC buy, `PLACE_NATIVE` takes a share quantity and a price. An immediate buy uses a pUSD budget. To place only one order in a continuous contract, persist the decision in the callback state with events enabled and emit no further positive quantity. Acknowledgement and execution are separate outcomes.

In Import Strategy, open an Agent proposal or choose a JSON contract. Use Strategy component for the matching .py or .exe file. Expand Contract details to inspect the JSON. Review the outcome, allocation, limits and expiry before confirming. Existing registered Polymarket outcomes can be selected for a first grant. The service does not extend an existing grant to a new market automatically. A Windows Python worker needs a direct interpreter that the restricted process can start.

Pass this synthetic example to MCP `compose_strategy`. Use the exact book binding from `list_datasets` for your own data. The digest here identifies the [Python example](../examples/custom-strategy/inventory_target.py) in this checkout. Recompute it from the local file bytes if line endings or contents differ.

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

The template uses one Spot book with both best prices and depth of at least one. It derives the execution scope, book trigger, empty component plan and two [native rules](../examples/custom-strategy/run.py). The first calls `inventory_target` version 1. The second uses its `target` output for `TARGET_POSITION_IOC`. The example worker targets `size` when flat at or below the entry bid and zero at or above the exit bid. Use positive decimal strings with entry below exit.

For a [standalone Rust worker](../examples/custom-strategy/process/src/main.rs), set `language` to `RUST_PROCESS` and supply the executable digest. For linked `RUST`, use the matching `rust_strategies` digest from `get_strategy_language`. External digests identify [locally staged workers](custom-strategies.md). Composition validates the native request without loading or executing a worker. Never send code, commands, paths or credentials.

For external workers the example requests Backtest. To request Paper compatibility add `"order_deadline_ns": 2000000000` inside `inventory_target`. Check `ok`, `validation` and `request.manifest.mode_compat` before reusing the returned request. Composition grants no execution authority.

For a Binance Spot live-compatible draft, supply the matching Binance book binding, `native_ioc: true` and a positive `order_deadline_ns`. The template selects `python_worker` or `rust_worker` for external callbacks. The simulated venue above is ineligible. Pass the validated `request` to `generate_contract` as `strategy` for a separate draft. No worker is staged, account enabled or order sent by composition.

Run `python -B tests/test_custom_worker_template.py` from the repository root. Set `MYRMEON_MCP_REPLAY_BIN` to a matching local replay executable for the native composition checks. These checks skip when the variable is unset.
