# ADR 0019 · Account order history

[简体中文](0019-account-activity_CN.md)

Accepted in the candidate. The order service exposes one time-ordered page for the selected account. Each installed order appears once. A one-time request without an order keeps its own row. The desktop can filter the current page without loading earlier records. Contract actions keep their original scope.

The Core maintains an ordered index during admission and replay and rebuilds it during snapshot restore. Order creation time determines position. Equal timestamps use the request sequence or order ID. Changes in fill or cancel status do not move the order. A page seek costs O(log n + page size), excluding details of returned orders. The trade-off is one extra index entry per record. Revisit memory use if history grows. Sorting all historical records on each refresh would block the service loop.

New terminal requests without orders retain the original time and sequence when available. Earlier snapshots can only supply the recorded transition. Checkpoint readers on this branch accept both layouts. Do not assume older executables can replay the new fields. See [forward recovery](0009-ledger-forward-recovery.md).

Evidence includes account_activity_pages_include_strategy_orders_and_requests, activity_preserves_submission_order_through_snapshot_and_replay and tools/check_personal_scope.py.
