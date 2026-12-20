# 开发日志

[English](DEVLOG.md) · **简体中文**

按日期倒序记录主要改动、验证范围和发布状态。缺陷复现与回归入口见 [defect_CN.md](defect_CN.md)。

## 2026-12-20 · 工程文档与交付记录

[系统架构](https://github.com/linz1900/myrmeon-quant/blob/main/ARCHITECTURE_CN.md) · [决策记录](https://github.com/linz1900/myrmeon-quant/blob/main/docs/adr/README_CN.md) · [路线图](https://github.com/linz1900/myrmeon-quant/blob/main/ROADMAP_CN.md) · [测试指南](https://github.com/linz1900/myrmeon-quant/blob/main/TESTING_CN.md) · [版本验收](https://github.com/linz1900/myrmeon-quant/blob/main/VALIDATION-2.3.1_CN.md)

- 回填六项架构决策，记录已采用的设计与仍待验证的边界。逐标的精度校验（PREC-01）和桌面资金与风控流程（UI-01）仍待交付。
- 本机候选包对应 `8cf1359`，9 个原生程序与构建产物一致，干净环境检查 8/8 通过。`26814ac` 另补充精度事项。修复分支已快进合并至主分支，未发布 GitHub Release。

## 2026-12-20 · 2.3.1 候选版 · 受控现货资金轮换

- `73cd83f` 补充账户与策略同时启用保护的模拟成交、重放和再投入测试。
- `4450b53` 增加仅统计和账户保护两种进程场景。使用本地回环、隔离数据库和合成余额。
- `29c17a1` 依据当前风险记录核验划拨，在日志确认并释放资金后更新估值。保留原有日损、回撤、撤单凭据和未决责任检查。
- 核心 371 项、运行时选测 249 项、网关与重放 49 项通过。13 项按标记忽略，运行时另有 408 项未选入。7 个独立进程场景通过。未验证真实交易所或永续资金轮换。

## 2026-12-20 · 前序修复回填

- `df450ac`、`101d05c` 修正现货成交乱序对 FIFO 的影响，覆盖已发生卖出的冲突。
- 截至 `b742d90`，个人交易与策略使用统一账户账本。新配置省略独立资金池开关。历史审批、账本及回退要求见 [账户升级说明](docs/live-account-upgrades.md)。
- `beb395a` 更新中英文首页，公开 12 次现货延迟测量及测量边界。
