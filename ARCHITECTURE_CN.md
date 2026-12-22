# Myrmeon 架构

[English](ARCHITECTURE.md) · **简体中文**

[ADR 0021 · 候选版维护停止与恢复](docs/adr/0021-candidate-maintenance_CN.md)

[ADR 0020 · 现金合同与外部策略进程](docs/adr/0020-cash-worker_CN.md)

[ADR 0019 · 账户订单历史](docs/adr/0019-account-activity_CN.md)

[ADR-0018 · 市场费率归属](docs/adr/0018-market-fees_CN.md)

[ADR-0017](docs/adr/0017-order-inputs_CN.md) 规定固定限价、持续合同和重启核对所需的数据。回执查询只读取原请求，不提交订单。

普通控制状态不计算历史损益。桌面在本地汇总所选账户的策略读数。服务核对失败或登记属于旧版时，桥接层可检查该登记绑定的本机数据库端口，连接预算 200 毫秒。读取不会启动写入者、修改审批或授权划款。[ADR-0014](docs/adr/0014-status-history.md)

## 2026-12-21 · 本人风控 · 未发布候选

沿用原有的操作员身份、账本归属、版本、日志及回执。正式 LIVE 策略命令核对原资金授权编号、当前代次和财务修订。维护规则不依赖资金授权仍然有效，不恢复已撤销的授权，也不划款或下单。原有委派范围和收紧限制继续生效。 [ADR-0011](docs/adr/0011-owner-loss-controls.md)


沿着一笔策略订单可以区分三种记录。MCP 命令回执回答管理请求如何处理，Journal 记录风险域内已持久化的经济事件，场所回报提供订单与成交证据。排查时先确定缺少哪种证据，避免把管理命令成功理解为已经成交。

## 运行时全景

箭头表示主要调用或数据流。图中展开了 Trading Service 内部的职责，省略了部分回执、监控和进程管理通道。不同运行模式只使用其中一部分。

```mermaid
flowchart TB
    A["AI 客户端"] -->|stdio| M["Python MCP"]
    M --> L["管理命令账本"]
    M --> R["myrmeon-replay 研究入口"]
    M --> C["myrmeon-control"]
    U["桌面工作台"] --> T["Tauri 与 Python 桥接"]
    T -->|状态查询与已审核操作| C
    C -->|控制命令| S
    D["行情 Reader"] -->|行情切片| W["策略 Worker"]
    W -->|提案| S
    subgraph TS["Trading Service 进程"]
        S["风险域服务与 EconomicCore"] -->|一次性发送许可| G["Gateway"]
        G -->|传输事实| S
        G --> V["场所适配器"]
    end
    V --> X["模拟或外部场所"]
    X -->|场所回报| S
    S -->|经济事件 IPC| J["独立 Journal"]
    J --> P[("PostgreSQL")]
    P -->|恢复时读取| H["恢复与对账"]
    H -->|重建状态| S
```

[Supervisor](native/myrmeon-runtime/src/supervisor.rs) 负责组件启停和控制协调。它不授予交易权限。[MCP 入口](src/myrmeon/runtime/mcp_server.py) 加载 [Python 服务](mcp/myrmeon_mcp_server.py)，其 stdio 会话与交易服务的生命周期分离。客户端断开不能作为交易已停止的证据。

## 三条关键链路

1. **研究与回测**。[产品工具](mcp/myrmeon_mcp_product.py) 可通过 `myrmeon-replay --research` 调用原生研究功能。[进程内回测驱动](native/myrmeon-runtime/src/backtest.rs) 用虚拟时间推进历史数据、策略计算和模拟撮合，复用经济内核。这条回测路径无需运行图中的网络服务或 PostgreSQL。
2. **管理与操作**。MCP 侧通过[策略与授权检查](mcp/myrmeon_mcp_policy.py)、[持久命令账本](mcp/myrmeon_mcp_ledger.py)及 [Rust 桥接](mcp/myrmeon_mcp_rustbridge.py)处理受控请求。桌面则由 [Tauri](desktop/src-tauri/src/lib.rs) 调用[工作台桥接](desktop/bridge/workbench_bridge.py)，部分操作经 [operator_live](desktop/bridge/operator_live.py) 调用同一个原生控制客户端。两条入口有各自的处理逻辑，修改一侧时应单独检查另一侧。
3. **行情到执行**。[Reader](native/myrmeon-runtime/src/reader.rs) 发布固定版本的行情切片，原始数据另行归档。[Worker](native/myrmeon-runtime/src/worker.rs) 在组件计划模式下先更新声明的组件，命中决策通道才可能生成提案。[Service](native/myrmeon-runtime/src/service.rs) 持有风险域的经济状态并决定能否发送。[Gateway](native/myrmeon-runtime/src/gateway.rs) 在实际写出前复核授权，通过[适配器](native/myrmeon-runtime/src/adapter.rs)访问场所，再把传输事实交回服务处理。MCP 不参与逐单发送。

### 桌面资金与风控

[资金桥接](desktop/bridge/funding_bridge.py)核对选定账户与原服务。符合 [ADR 0010](docs/adr/0010-prediction-principal_CN.md) 的币安现货及 Polymarket 个人实盘账户可授权本金并在本账户分账之间划拨。这不会授予交易、合同、利润管理、风控或委派权限。Polymarket 个人实盘复用同一次原服务状态查询，通过[账户快照](desktop/bridge/funding_view.py)展示已核实的计价资产、其他资产及订单风险。账户观测不能授予操作权限，也不作为策略分账余额。其他个人实盘账户仍只读展示账户状态。受控币安现货回环环境与模拟环境分别核验允许的操作。桌面保留审核过的原计划，分派前记录尝试，结果不确定时按原命令号核对。经济变更只能由原服务记账。[ADR 0007](docs/adr/0007-desktop-funding-reviews_CN.md) 说明权限范围、副作用和回执处理。

## 源码分层与依赖边界

下表按 [Cargo 工作区](native/Cargo.toml) 内的直接依赖列出。进程间通信与 crate 依赖是两种不同关系。

| 模块 | 主要职责 | 直接依赖的工作区 crate |
| --- | --- | --- |
| [myrmeon-core](native/myrmeon-core/Cargo.toml) | [经济状态转换](native/myrmeon-core/src/core.rs)、风险、策略与模拟撮合 | 无 |
| [myrmeon-market-state](native/myrmeon-market-state/Cargo.toml) | [行情状态与订单簿结构](native/myrmeon-market-state/src/lib.rs) | 无 |
| [myrmeon-platform](native/myrmeon-platform/Cargo.toml) | 时钟、进程、IPC、持久化与 PostgreSQL 访问 | core |
| [myrmeon-runtime](native/myrmeon-runtime/Cargo.toml) | [可执行入口](native/myrmeon-runtime/src/bin)、服务编排、回测、场所接入与恢复 | core、platform、market-state |

修改经济规则时从 core 的事件和状态转换入手，同时检查回测与重放。新增场所协议时从 runtime 的适配器入手，避免把网络连接或数据库访问引入经济内核。

## 不变量与故障恢复

- **命令去重**。对纳入 DurableLedger 的写命令，先记录意图，再执行副作用并保存回执。相同命令重试时复用已有回执。若账本标记为 `UNCERTAIN_EFFECT`，拒绝重新派发，应先核对原命令与相关外部记录。
- **单一经济状态所有者**。每个风险域由 Service 持有一个 EconomicCore。Gateway 报告传输事实，[Journal](native/myrmeon-runtime/src/journal.rs) 持久化事件，两者均不独立做资金决策。STOP 受作用域约束，不能据此推断其他策略已停，也不能撤销已写出的请求。
- **跨代序列连续**。同一 `stream_id` 的运行代次 `epoch` 可以变化，经济事件序号保持连续。若上次持久前缀为 D，下一条事件从 D + 1 开始。遇到缺口、摘要不符或序号回退时，恢复应保持阻塞。

### 交易服务重启时的检查顺序

1. 保持发送关闭，按原静态配置或兼容基线构建内核。[恢复模块](native/myrmeon-runtime/src/recovery.rs) 只读校验 Journal 持久前缀，按绝对序号重放尚未应用的事件。
2. 对照独立场所证据。以模拟场所成交记录为例，无法归属的成交、未解决的成交差异或缺少场所证据的本地未结订单都会阻止恢复完成。对账产生的修正仍经 Journal 确认持久化。
3. 分别检查经济恢复完成、持久 STOP 状态和可信恢复批准。重放完成本身不授予发送权限。Worker 私有状态另按[检查点逻辑](native/myrmeon-runtime/src/worker_checkpoint.rs)处理，不能从经济序号推断策略已恢复。

可结合[网关重启与重复重放测试](native/myrmeon-runtime/src/recovery_gateway_tests.rs)和[日志归档重启测试](native/myrmeon-runtime/src/journal_archive_restart_pg_tests.rs)核对边界条件。架构取舍及其演进见[架构决策记录](docs/adr/README_CN.md)。

[ADR 0009 · LIVE 本金写入后的前向恢复](docs/adr/0009-ledger-forward-recovery_CN.md)

## 2026-12-21 · 动态撤单与收益核验 · 未发布

[ADR-0012](docs/adr/0012-desk-cancellation.md) 本人可逐单撤销当前合同下归属已核实的现金策略订单，含合同到期、授权撤销或同一 Grant 续期后。撤单复用服务时限、原合同及分账、授权代次、订单修订和日志回执。自动退场另需有效租约和已批准的退出条款，组合退场预检同步核验租约。

此前资金桥直接采用循环计数器，可能把未扣 POL 成本的金额当成净收益。现在核心通过已有结算索引核对可用性，桥接层只以 book_realized_profit 作为循环分账的净收益。quote_realized_net 仅保留报价币金额。旧回复缺少核验字段时不推断收益。

## 2026-12-21 · 成交排序与 Windows 回归

Polymarket 继续按原生成交编号去重。恢复时对同次采集的已核实成交按区块高度、数字日志序号排序。实时仅对同一订单单轮取得的回执排序，每轮仍最多检查两笔交易。没有改写历史日志。 跨轮、跨订单实时到达顺序与已消耗 FIFO 批次的追溯修正仍未解决。未证明所有到达顺序下的本金占额一致。

## 归档未交易的 Polymarket 旧服务 · 未发布

只换配置目录无法解除钱包绑定。复用账户、资金和登记目录的既有锁，网络读取不占用登记目录锁。一次原子替换将目标旧登记归档并创建新版本。旧版本不得加载或授权新开户，其他账户的登记不变。旧版 v1 审批文件保持原样，明确归档后如存在 v1，新审批写入独立的 v2 文件。已有 v2 记录继续有效。不迁移账本、余额或授权。 [ADR-0013](docs/adr/0013-polymarket-handoff.md)
