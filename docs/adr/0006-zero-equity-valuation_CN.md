# ADR 0006 资金确认后重算归零策略的权益

> 历史决策。资金、合同和收益条款以[现行现金分账规则](../cash-books_CN.md)为准。

[English](0006-zero-equity-valuation.md) · **简体中文**

**状态**　回溯记录。G01 于 2026-12-20 修复（`29c17a1`），验收范围限于受控现货划拨。

## 背景

仅开启统计或亏损阈值尚未触发时，持久风险记录也曾阻止全退、全拆。划拨待确认期间，余额尚未释放，估值可能暂时失败。原流程在确认后缺少重算，策略归零后无法取得有效读数。

## 决策

- [风险记录检查](../../native/myrmeon-core/src/risk_records.rs) 区分当前亏损读数与历史撤单回执。[划拨入口](../../native/myrmeon-runtime/src/service/capital.rs) 核对来源和目标的当前风控证据。已触发限制、仍有结算责任或证据不完整时继续拒绝。
- 资金日志确认并释放余额后，若已启用统计或亏损保护且事件影响估值，由[原估值模块](../../native/myrmeon-runtime/src/service/protection/loss.rs) 根据释放后的账本重算，避免重复计入资金流。
- 对已建立估值基准且现金已核实的策略，归零时用实际转出额计算转出前的风险读数，再记权益为零。没有转出时按全损检查阈值。再投入时保留历史峰值、当日亏损和已触发的限制。

## 取舍与边界

清空风险历史会让重新投入绕过保护。等待估值证据落盘会推迟下一笔划拨，但能区分资金确认与风控记录完整这两个时点。若仅资金事件落盘就中断，恢复后保留 `INCOMPLETE_RISK_PREFIX` 限制，新行情无法补足中断前的证据。

## 验证与重新评估

[核心测试](../../native/myrmeon-core/tests/capital_management/desk.rs) 中的 `desk_loss_evidence` 用例覆盖撤单历史和不完整记录。[运行时测试](../../native/myrmeon-runtime/src/service/operator_sim_tests.rs) 的 `revolving_exit_with_loss_replays_protection_and_requires_flat_inventory` 覆盖全退、全拆、阈值触发和中断恢复。投入 80、扣费 0.008 后可全退 79.992 或分给两方各 39.996。原策略再投入 19.998 后，日损仍为 0.008，回撤为 1 个基点。

扩展到有保证金或负权益的场景，或改变资金确认、余额释放与风险记录的持久化顺序时，需重新验证归零判定和中断恢复。
