# ADR 0008 — 将模拟资金审批绑定到单一本地模拟交易所

> 历史决策。资金、合同和收益条款以[现行现金分账规则](../cash-books_CN.md)为准。

[English](0008-paper-capital-approvals.md) · **简体中文**

**状态** — 2026-12-20 在工作树中采用。本记录覆盖 F03、F11、F12 的资金型模拟现货合同。下列检查使用隔离测试进程，不能证明已安装、发布、完成桌面交互或获得实盘权限。

## 背景与决策

现有[模拟策略生命周期](../../native/myrmeon-runtime/src/service_lifecycle.rs)要求安装前已有静态分账。[资金服务](../../native/myrmeon-runtime/src/service/capital.rs)拒绝在同名静态分账上建立动态合同。把部署审批复用于资金合同会改变资金获准用途。另起写入者会割裂同一账户的经济历史。

沿用原 Service、Economic Core、Journal、Worker 票据和 Gateway 租约。[准入条件](../../native/myrmeon-runtime/src/service/capital/paper.rs)限定为单标的、按报价资产收费的本地现货模拟交易所。要求原有的普通模拟单写入者租约，服务、交易所、Journal 和恢复数据库均使用环回地址，有交易所记录文件、独立控制凭据、相符的逻辑运行号和时间线，以及指定的管理主体。排除静态分账、库存、非报价资产持有量、已管理的策略 ID、静态执行授权、预备单次合同、区间服务和原生交易所适配器。服务核验模拟交易所的账户和费用证据后，才能创建资金管理对象。满足条件本身不授予资金权限。

## 审批与执行

1. **原有私有操作员**用 `myrmeon-control capital grant` 为单个账户签发授权，用 `capital revoke` 撤销。[原生审核](../../native/myrmeon-runtime/src/credentials/capital.rs)继续在 `capital-reviews.sec` 中记录和核验精确请求。新增的模拟成员使用 `paper_service_sha256`，即原服务文档的规范 JSON 摘要，替代实盘凭据修订号。通道、控制文件与操作员主体必须相符。只支持第一代授权、复投上限为零、任务禁止追加本金。授权来源为模拟账户的未分配现金。单独授权不动钱。
2. **分配**使用独立审核的 `ALLOCATE` 命令。服务配置指定的 `strategy_management.approvals_file` 沿用 `myrmeon-mcp-approvals/1` 格式。新增的 `capital_manage / capital_allocate` 记录绑定完整规范命令。新增的 `capital_use` 记录绑定授权 ID、代次、分账、策略、清单、程序和两项摘要。动作名区分 `capital_activate_contract` 和 `submit_single_contract`。每份审批均须有唯一引用，相符的服务摘要、主体与环境，独立审批人、`used=false` 和未过期权限。操作员独立提供这些记录。桌面按钮不会创建审批。Journal 约束命令身份及第一代合同的使用。
3. **预检**只核验已有分账，不动钱、不启动 Worker。[桌面适配器](../../desktop/bridge/funding_paper.py)保留命令原文。服务将其绑定到审批、资金授权、财务修订号和执行授权代次，时效最长 60 秒，且不超过合同及审批期限。确认时重新核对原参数。过期、证据变化或写入者重启后须重新预检。
4. **激活**仅接受第一代合同，合同号必须等于命令号。持续合同的执行号为空。资金型单次使用相同命令号作为执行号，只允许一个恒真触发条件、固定正数目标数量、最优卖价买入、偏移量为零。服务按可信订单簿核对该笔现货 IOC 提案。排除原生交易所委托、外部策略和受管有序 Candle。预备单次仍单独核验执行许可及两项摘要。
5. **恢复**可读回已登记合同与决策，不重启 Worker。相同获批命令重送时返回原回执。审批缺失或过期可能阻止写入。核对时采用只读状态查询，区分合同登记、Worker 就绪、决策和模拟成交。

## 验证与限制

[进程探针](../../tools/check_paper_capital.py)包含可执行的独立审批记录示例。测试使用临时操作员目录和 PostgreSQL 集群，以及原生 Service、Worker、Reader、Journal 和模拟交易所。准备好包含清单验证器的候选二进制文件与测试 Python 环境后，在仓库根目录执行下列 PowerShell 命令。两个变量分别指向本机的候选和数据库二进制目录。

```powershell
python -B tools/check_paper_capital.py --bin-dir $BinDir --pg-bin $PgBin
python -B desktop/bridge/tests/check_paper_funding.py --suite managed --bin-dir $BinDir --pg-bin $PgBin
```

第一项探针已覆盖两类合同、拒绝 Agent 授权和拨款、另一笔获批拨款使旧预检失效、审批与合同条件不匹配、每个样本一次模拟成交、原回执重读、重启不拉起 Worker 及操作员撤销。[第二项探针](../../desktop/bridge/tests/check_paper_funding.py)驱动桥接命令。两项均不点击桌面窗口。

本次资金型模拟未开放续期、退回本金、自动签发审批、委派资金会话或合同替换。增加这些操作或扩至其他产品前须重新评估本决策。另见[桌面资金审核](0007-desktop-funding-reviews_CN.md)及[日志证据](0004-journal-as-economic-evidence_CN.md)。
