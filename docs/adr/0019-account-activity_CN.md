# ADR 0019 · 账户订单历史

[English](0019-account-activity.md)

候选版已采纳。订单服务按当前账户提供统一时间分页。每笔委托只展示一次。没有生成订单的单次请求保留独立记录。桌面可以筛选当前页，无需读取更早的历史。合同操作沿用原有作用域。

Core 在准入和回放时维护有序索引，恢复快照时重建。委托创建时间决定位置，同一时间以请求序号或订单编号区分。成交或撤单不改变排序。定位和读取一页的成本为 O(log n + 页大小)，另计本页订单明细。每条记录多占用一个索引项，历史增长后需要评估内存。每次刷新对全部历史排序会阻塞服务循环。

新版未生成委托的终态请求在有记录时保留原请求时间和序号。老快照只能使用已有状态记录时间。当前版本可读取两种格式，旧版程序回放新增字段的能力未经确认。参见[前向恢复](0009-ledger-forward-recovery.md)。

验证包括 account_activity_pages_include_strategy_orders_and_requests、activity_preserves_submission_order_through_snapshot_and_replay 和 tools/check_personal_scope.py。
