<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/myrmeon-logo-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/myrmeon-logo.svg">
    <img src="assets/myrmeon-logo.svg" alt="Myrmeon Quant" width="660">
  </picture>
  <h3>AI-Native Quantitative Research &amp; Trading Platform</h3>
  <p><strong>Research · Learn · Backtest · Trade</strong></p>
  <p>AI 原生量化研究与交易平台</p>
  <p>
    <strong><a href="https://github.com/linz1900/myrmeon-quant/releases/latest">下载 Windows x64</a></strong> ·
    <a href="RELEASE-NOTES.md">发行说明</a> ·
    <a href="#快速开始">快速开始</a> ·
    <a href="#个人交易与策略授权">交易授权</a> ·
    <a href="#系统架构">系统架构</a> ·
    <a href="#本机交易性能实测">性能</a> ·
    <a href="INSTALL.md">安装文档</a> ·
    <a href="README.md">English</a>
  </p>
  <p><strong>Windows x86-64</strong> · PolyForm Noncommercial License 1.0.0 · 本地优先</p>
</div>

**Myrmeon Quant 2.5.1 · Windows x64** · [发行说明](RELEASE-NOTES_CN.md) · [安装说明](INSTALL.md)

## 两种使用 AI 智能体的方式

Myrmeon Quant 负责计算。它的本地引擎处理行情数据，运行回测和模拟交易。你可以选择用哪种智能体来组织研究。

1. **使用你熟悉的编程智能体。** 将 Codex 或其他支持 MCP 的客户端接入 [Quant 的 MCP 服务](INSTALL.md#install-and-connect-from-an-agent)，就能在原来的工作环境中查询数据、开展实验、查看结果。
2. **使用 [Myrmeon Colony](https://github.com/linz1900/myrmeon-colony/blob/main/README_CN.md)。** 这是专为 Myrmeon Quant 设计、可独立安装的金融研究智能体。它通过 API 调用你选择的模型，通过 MCP 使用 Quant 的研究工具。Parent 负责组织研究，Ant 分头验证不同想法，Meta 独立复核证据。

市场总览分别显示功能支持情况和当前状态。打开「行情源」选择标的并开始录制。在「数据资料库」中统一搜索录制和导入记录。是否可用于回测还要看数据覆盖范围、完整性和引擎支持。

**Windows x64** · [声明式、Rust 和 Python 策略的回测与 Paper 对照](docs/custom-strategies.md) · [退场成本与操作](docs/wind-down-design.md) · [关联订单持久化与恢复](docs/local-order-groups.md) · [分批减仓与多腿模拟](docs/exit-schedule.md)

平台支持[自定义数据源](docs/custom-observations.md)、[独立 Rust 策略项目](examples/custom-strategy/process/src/main.rs)及[工作台普通下单和合同导入](docs/manual-live.md)。更改独立 Rust 策略只需重新编译策略项目并更新合同中的程序摘要，继续使用原生风控和账本。

**2.5.1** 在一个工作台中提供研究、模拟和个人实盘。完成账户与 PostgreSQL 配置后，双击打开工作台，在「实盘交易」中选择普通下单、导入合同或 Agent 提案。你可以直接下单和管理合同，无需切换 Windows 账户或启动 Agent。Agent 只能推送实盘提案。你确认后，引擎独立运行。过期提案不能覆盖你的操作。[操作和隔离范围](docs/manual-live.md)

新个人账户首次启用只确认账户政策，不发单。普通订单单独确认，由原生服务直接处理。同步期间可撤回，挂单后可按原单撤单。连接中断时先查原请求。

同一产品可在首次合同中登记多个币安现货标的、Polymarket 结果代币，或为币安单向全仓永续的各标的指定唯一策略。普通订单按标的复用分账，各策略共用账户上限。永续全仓风险由整个钱包承担。每份合同仍需确认。恢复时核对原账本和独立成交证据，旧单不会自动重发。[账户复用与恢复条件](docs/manual-live.md#reuse-a-personal-account)

**2.2.0 新增** · [比较多路行情与模拟交易成本，在影子运行和模拟交易中连续换期](docs/interval-series.md)。可按需[启用组件异常重启](docs/lane-operations.md#optional-child-process-restart)，默认关闭，不会授予交易权限。

## 为什么选择 Myrmeon？

> **这个项目的目标是让个人交易者也能使用过去只有专业量化团队才具备的研究工具。**

Myrmeon Quant 是一个源码可见、本地优先的 AI 原生量化研究与交易平台，采用 **Rust 原生交易内核**。它将行情数据、策略开发、机器学习、回测与实盘执行整合到个人电脑上。

你可以与 AI Agent 共同探索市场、验证假设和开发策略，也可以让它自主开展研究。你可以授权 Agent 管理 Paper 策略或提交实盘提案。数据、账户与交易权限始终由用户掌控。

Myrmeon 希望实现的是：**更高质量的研究，更少重复的工程工作。**

除了降低量化研究的门槛，Myrmeon 最初的构想还源于一个更深层的研究问题：**在充满巨大不确定性的金融市场中，智能如何捕捉那一丝确定性？**

金融市场为探索这个问题提供了一个极具挑战性的环境：市场条件不断变化，原本有效的信号可能失效，实验结果也往往难以解释。一个值得探索的方向，是在可靠的金融核算、明确的交易授权边界和足够的交易性能基础上，构建一个让 AI 自由探索、学习和迭代的空间。Myrmeon 并不预设某种交易策略或研究方法，而是希望为这一探索提供所需的基础设施。

我们所说的递归改进（Recursive Improvement），是使用者与 AI Agent 共同演进的过程。Agent 从实验和反馈中改进研究方法，使用者也在一次次协作中学会如何提出更好的问题、引导探索、判断证据，并决定何时改变方向。Myrmeon 希望让双方都能回看每一次决策、检验每一次改进，把积累的经验带进下一轮探索。

## Myrmeon 能帮你做什么？

**个人交易有三个入口。** Agent 可以研究、回测并准备草稿。你选择账户、核对内容，在 Myrmeon 确认。推送成功只代表草稿已送达。

<img src="assets/01-research-workflow-cn.svg" width="100%" alt="手填订单、接收 Agent 提案或粘贴合同，由你在工作台确认。">

**不接 MCP 也能用。** 让 Agent 按[合同样例](examples/manual-live/README.md)输出一份完整 JSON。复制 JSON 本身，粘贴到「导入合同」，点击「检查合同」，确认账户、市场、方向、金额、期限及策略权限后再提交。不要在合同里填写密钥。若响应中断，先查原请求，避免重复下单。

## 快速开始

### 让 AI Agent 帮你安装

使用 Codex 或其他本地编程 Agent？直接复制以下 Prompt：

```text
请从 https://github.com/linz1900/myrmeon-quant 安装 Myrmeon Quant。
阅读 INSTALL.md 和 AGENTS.md，使用当前官方发行包，
在同一套本地环境中配置桌面工作台和 MCP，并运行随包示例回测。
保留已有用户数据，仅在必要授权或凭据需要我确认时询问我。
不要启用实盘交易，不使用真实资金。
```

### 手动安装

1. 从 [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases) 下载 Windows x86-64 发行包，并核对校验和。
2. 按照 [INSTALL.md](INSTALL.md) 完成初始化，通过随包启动入口打开桌面工作台。
3. 按安装文档接入本地 Agent，授予所需的研究和数据权限，再通过 [AGENTS.md](AGENTS.md) 选择工作区采用的 Parent、Context Management 或 Strategy Operations 方法。
4. 对 Agent 说「Myrmeon 启动」即可进入交互模式。需要时再要求打开工作台或运行随包合成数据示例回测。这个示例不需要真实交易所账户或真实资金。

预编译桌面发行包不要求用户安装 Rust 或前端开发工具链，实际运行依赖以安装文档为准。Paper 和 Live 使用已配置的本地 PostgreSQL Journal。桌面、MCP 和 CLI 共用同一套安装环境及用户数据。

本版使用新的 ConfigRoot，连接 Paper 或 Live 时使用新的专用数据库。可以复用兼容的 64 位 Python 3.12 环境以及现有 DataRoot，包括研究报告、自定义 Skills 和原始文件。[已有安装的切换说明](docs/MIGRATION.md)

## AI 原生研究与持续改进

**量化研究应该不断积累知识，而不仅仅是积累回测结果。**

蚁群中，每只蚂蚁遵循简单而严格的规则，通过局部信号与同伴互动，整个群体却能形成复杂的协作行为。这给 Myrmeon 的设计带来了一个具体问题：一个 Agent 应该留下什么，才能让另一个 Agent 接着做研究？一次失败的实验、支持结论的证据，以及尚未解开的疑点，都可以成为下一轮探索的起点。

<p align="center">
  <img src="assets/02-continuous-improvement-cn.svg" alt="主代理组织研究并评估结果。持续研究完成首轮实质性分析后，元研究员按需查阅证据、记录决策路径并在必要时提醒主代理。各代理可复用工作区工具并验证方法改进。" width="100%">
</p>

**Parent** 协调研究，按需加载实验指南和协作模板。持续研究完成首轮分析后，支持委派的宿主可启动独立的 **Meta-Researcher（元研究员）**。它自主选择证据，记录研究方向为何改变，并在有帮助时提出建议。研究无需等待回复。

同一会话切换任务时，只要宿主和权限范围允许，主代理会复用同一位元研究员。新会话可以通过[本地元研究笔记](RSI-WORKSPACE.md#independent-observation-and-reuse)继续探索此前的问题，无需加载完整对话。

开发新工具前，代理会先查看相关平台能力和共享工具索引。已有工作区可[比较并采用新版方法](RSI-WORKSPACE.md#independent-observation-and-reuse)，保留自定义版本。

**Context Management** 帮助代理恢复相关工作，**Strategy Operations** 指导策略运行与管理。

现有的 RSI 框架为研究方法的持续改进提供了一个起点：Agent 可以根据实验反馈调整 Skills、比较不同方法，并保留过去的版本。受支持的策略模型也可以在运行过程中，根据新的市场观测进行增量学习。

### 与 Agent 共同研究，或让它自主工作

默认使用互动模式，也可以明确选择无人值守模式，指定目标、范围和期限。持续的 Agent 研究需要外部宿主或调度器保持运行；已部署的原生策略不依赖 Agent、MCP 或桌面持续在线。

研究报告保存结论背后的证据。研究记忆、报告及自定义 Skills 属于用户，受支持的升级不会覆盖这些资产。缺少证据时应如实说明，而不是虚构结果。

[Agent 指引](AGENTS.md) · [RSI 基本原则](RSI-CHARTER.md) · [RSI 工作区](RSI-WORKSPACE.md) · [策略与在线学习](docs/capabilities/Strategy-and-learning.md)

## 个人交易与策略授权

<img src="assets/03-account-ledger-cn.svg" width="100%" alt="个人订单逐笔确认，策略按合同授权。两者受账户总限额约束，资金、挂单和成交分别记账。">

个人订单和策略共用账户账本与账户总限额。账本分别记录个人交易和各策略占用的资金、订单与成交。**记账归属不授予交易权限。** 新个人账户在桌面端核对钱包和限额后启用，逐笔确认订单。策略须单独审核预算、分组范围和有效期。Agent 提案不能修改或撤销个人订单。

**破坏性升级，须重新初始化。** 先[核对交易所状态并保留旧数据](docs/live-account-upgrades_CN.md)。新配置不写 `capital_management`。在[资金与风控](docs/desktop-funding_CN.md)调整预算和有效期，另行确认划拨和合同。详见[现金分账规则](docs/cash-books_CN.md)。

[实盘账户升级与回退](docs/live-account-upgrades.md) · [Agent 权限](mcp/README.md#ai-access-model-current) · [USD-M 账户责任](docs/lane-operations.md#authorize-a-dedicated-binance-usd-m-account)

## 支持的市场与交易模式

| 市场 | 支持的行情数据 |
| --- | --- |
| **Binance Spot** | 盘口快照及增量、报价、聚合成交、逐笔成交（显式订阅） |
| **Binance USD-M 永续合约** | 盘口、报价、聚合成交、标记价、指数价及资金费率观测 |
| **Polymarket** | 各 outcome 的盘口、报价、成交及公开市场发现 |

三个市场共享研究与执行框架，同时遵循各自的金融规则。数据覆盖及市场访问取决于实际来源，详见[各市场支持的订单类型](docs/capabilities/Strategy-and-learning.md#venue-native-orders)。

| | Backtest 回测 | Paper 模拟交易 | Live 实盘 |
| --- | --- | --- | --- |
| **行情输入** | 已记录行情 | 实时或受控行情 | 实时行情 |
| **执行方式** | 历史模拟 | 独立模拟交易所 | 经授权的交易所适配器 |
| **资金** | 模拟 | 模拟 | 明确授权的真实资金 |
| **用途** | 验证研究假设 | 不使用真实资金，观察策略实际运行 | 执行已授权的交易活动 |

三种模式共享策略与金融语义，但时钟和执行假设有所区别。桌面工作台用于查看行情、策略、报告及交易记录，实盘订单可在桌面端审核并确认。[执行模式](docs/capabilities/Modes-and-operations.md)

## 行情数据与可复现研究

无需运行策略，即可独立采集行情、读取公开市场快照、近期行情与历史数据。支持压缩原始归档、标准化 JSONL/Parquet、已有数据集和经过核验的远程文件。

历史实验保留数据身份、时间、质量、策略版本和参数。回测考虑手续费、延迟、价差、可见流动性及部分成交。缺失数据与估值不静默补造；行情资金费率不等同于实际资金费收支。

当前模拟器不建模被动限价单排队优先级、内生市场冲击、强平及通用的历史资金费和预测市场兑付结算。详见[行情数据](docs/capabilities/Market-data.md)、[研究参数](docs/research-parameters.md)和[模拟执行限制](docs/capabilities/Modes-and-operations.md)。

### 研究先于收益

一项策略在 69 次历史回测中有 62 次取得了 50% 的收益，看上去成功率接近 90%，值得部署。AI Agent 用 Myrmeon 进一步追问了三个问题。

- 测试独立吗？69 次回测只有 44 条不同的交易路径，许多路径共享市场环境，一轮牛市就可能贡献多次成功。
- 改变起点会怎样？参数和结束时间相同，从 2024 年 1 月开始收益为 22.25%，晚三个月开始则亏损 6.53%。
- 收益来自哪里？另一次归因测试中，单段趋势贡献了 59.68 USDT 毛利，高于所有持有期合计的 52.38 USDT，其余时段合计亏损。

另一个 AI 生成的策略插件在决策时读到了未来数据。用 Myrmeon 找到并修正前视偏差后，先前的盈利优势消失了。

Agent 可以用 Myrmeon 质疑假设、调查异常结果、运行对照实验并保留研究结论。经不起检验的策略同样有研究价值。

### 纪律先于执行

Myrmeon 不允许 AI Agent 直接下单。在将一个交易想法付诸实践之前，Agent 必须先将其表达为一份策略合同。合同定义了策略如何做出决策、如何使用资金，以及在什么条件下运行。经用户批准后，由执行引擎负责执行。

我认为，人类交易中的情绪化行为与机器学习中的过拟合之间存在一种有趣的相似性。一个因为连续几次亏损就放弃原有策略的交易者，与一个过度适应近期观测数据的模型，可能正在犯本质相同的错误。两者都赋予了有限的证据过大的权重。

AI Agent 同样容易受到这种倾向的影响。尤其是它们能够构造出极具说服力的解释，这使得我们有时很难区分真正的洞察与对噪声的反应。

策略合同让决策过程变得明确、可追溯、可修正。当事情出错时，我们可以重新审视假设、检查证据，并改进策略。

**好的决策可能亏钱，坏的决策也可能赚钱。我们应该为自己做出的决策负责，而不能仅凭决策产生的结果来评价它。**

## 系统架构

### 实时订单如何执行

<img src="assets/04-system-architecture-cn.svg" width="100%" alt="手动单与策略单共用风控和执行通道，核实成交后更新持仓。">

普通订单无需启动研究任务。持续策略按已批准的合同运行。发送结果未知时保留原责任并按原身份查证。只有核实成交后才更新对应持仓。

### Polymarket 个人账户如何增量更新

<img src="assets/06-incremental-updates-cn.svg" width="100%" alt="按变更刷新订单，持续跟踪未决责任，重启时重建索引。">

增量维护减少交易线程反复扫描历史的成本。后台仍须核对当前截点的证据。外部挂单只影响相关资源的可用量，不归入策略收益。

Rust 原生交易内核将行情采集、策略计算、订单执行与持久化分开。持续策略可以直接响应行情，不需要等待 AI Agent 或常规管理操作。桌面工作台使用 Tauri 和 React，本地 MCP 使用 Python。

金融内核采用定点数计算，当前 Candle 构建使用 CPU。可选 CPU 亲和性及更多技术细节见[能力目录](CAPABILITIES.md)。

可选的恢复与运行机制详见[运行选项与默认值](docs/runtime-options.md)。

## 本机交易性能实测

**2.3.1 候选版在本机处理了 24,576 笔模拟现货订单。** 计时从订单计划到达的时刻开始，到内核处理完最后一条模拟回报为止。中位耗时为 **0.2584 毫秒**，P99 为 **0.4284 毫秒**。有 15 笔超过 1 毫秒，其中 10 笔集中在第 10 轮。

<img src="assets/05-local-performance-cn.svg" width="100%" alt="12 轮本机现货内核实验。每轮 P99 均低于 1 毫秒，最大单笔耗时 3.2207 毫秒。">

| 处理路径 | 订单数 | P50 (ms) | P95 (ms) | P99 (ms) | 最大值 (ms) | 超过 1 ms |
|---|---:|---:|---:|---:|---:|---:|
| 模拟成交 | 12,288 | 0.2305 | 0.3058 | 0.3955 | 3.2207 | 6 |
| 接受后撤单 | 12,288 | 0.2735 | 0.3500 | 0.4632 | 2.6172 | 9 |
| **合计** | **24,576** | **0.2584** | **0.3341** | **0.4284** | **3.2207** | **15** |

每隔 1 毫秒安排一笔限价买单，交替模拟成交和接受后撤单。计时包含调度延迟、内核准入、资金预留、模拟回报和结算。策略计算、日志落盘、网络通信及真实交易所处理均在计时范围之外。实盘延迟不能从本表推算。

<details>
<summary>复现实验与统计方法</summary>

在 Windows x64、Intel Core i7-14650HX 上测试提交 `b742d90`，使用 Rust 1.100.1 的 release 测试构建。依赖就绪后，在源码的 `native` 目录执行以下命令 12 次。

```sh
cargo test --release --locked --offline -p myrmeon-core --lib t17_order_lifecycle -- --ignored --nocapture --test-threads=1
```

每次预热 256 笔，再计入 8 批、每批 256 笔。保留全部 12 轮。取 `ORDER` 行末列的纳秒数，按订单合并排序，以向上取整的百分位排名取值。第 3 列偶数为成交，奇数为撤单。上图逐轮统计，表格合并全部样本。

</details>

<details>
<summary>历史对照 · 2.1.1 的行情中继到模拟交易所测试</summary>

两组测试的起止点不同，不能据此计算版本提速幅度。

| 市场 | 行情间隔 | 计分订单 | p50 | p95 | p99 | 最大值 |
|---|---|---:|---:|---:|---:|---:|
| Binance Spot | 12 ms | 10,032 | 1.445 | 1.645 | 1.971 | 3.832 |
| Binance Spot | 1–5 ms | 23,408 | 1.282 | 1.846 | 2.714 | 6.744 |
| Binance USD-M | 1–5 ms | 10,032 | 1.380 | 1.861 | 2.615 | 10.365 |

延迟单位为毫秒。2.1.1 候选版在本机使用 EMA(3,8)、启用风控和预热的 TLS 连接，测量从行情中继实际发布到模拟交易所收完订单请求头的时间。12 ms 为固定发流，1–5 ms 为随机发流。数据不含公网传输、交易所确认或成交时间。

</details>

## 未来方向

现有平台为进一步探索奠定了基础，接下来有三个值得持续推进的方向：

- **更高的交易性能。** 在个人计算设备上进一步降低交易延迟、提高处理吞吐量，并改善执行稳定性。
- **更灵活的机器学习组件。** 扩展对不同模型和学习方法的兼容性，使机器学习组件能够更灵活地接入、组合和扩展。
- **探索金融市场中的递归自我改进（RSI）。** 将金融市场这一高度不稳定、反馈充满噪声的环境作为研究沙盒，探索如何构建和评估 RSI，以及何种研究、学习和迭代的形式与方法，能够在市场条件不断变化的情况下带来有意义的持续改进。

## 平台与发行状态

官方预编译发行包面向 **Windows x86-64**。Linux 和 macOS 可自行尝试源码构建，暂不提供正式兼容性保证、预编译包或发布日期承诺。详见 [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases)。

回测、Paper 及部分 Live 和账本核算路径已通过受控环境验证。当前发行证据不包含真实私有账户资格验证、真实资金下单或 Live 历史正向数据验证。详见[发行说明与限制](RELEASE-NOTES.md)。

## 文档与开发

| 内容 | 文档入口 |
| --- | --- |
| 安装与升级 | [开始使用](START-HERE.md) · [安装](INSTALL.md) · [系统要求](REQUIREMENTS.md) · [升级与回滚](docs/MIGRATION.md) |
| Agent 与研究 | [Agent 指引](AGENTS.md) · [RSI 工作区](RSI-WORKSPACE.md) · [MCP](mcp/README.md) · [研究参数](docs/research-parameters.md) |
| 市场与策略 | [能力目录](CAPABILITIES.md) · [行情数据](docs/capabilities/Market-data.md) · [策略与在线学习](docs/capabilities/Strategy-and-learning.md) |
| 实际交易操作 | [运行环境操作](docs/lane-operations.md) · [凭据管理](docs/credentials.md) · [运行选项](docs/runtime-options.md) · [命令参考](docs/command-reference.md) |
| 发行与支持 | [发行说明](RELEASE-NOTES.md) · [常见问题排查](TROUBLESHOOTING.md) |
| 开发文档 | [架构](https://github.com/linz1900/myrmeon-quant/blob/main/ARCHITECTURE_CN.md) · [架构决策](https://github.com/linz1900/myrmeon-quant/blob/main/docs/adr/README_CN.md) · [路线图](https://github.com/linz1900/myrmeon-quant/blob/main/ROADMAP_CN.md) · [测试指南](https://github.com/linz1900/myrmeon-quant/blob/main/TESTING_CN.md) · [2.3.1 验收](https://github.com/linz1900/myrmeon-quant/blob/main/VALIDATION-2.3.1_CN.md) |

欢迎通过 GitHub Issues 提交可复现的问题、研究想法及贡献建议。请提供发行版本、市场、运行模式及脱敏证据。切勿公开 API Key、私钥、账户凭据或私人交易记录。

## 风险与许可证

Myrmeon 提供研究与交易基础设施，不提供投资建议或收益保证。交易具有风险，用户应对策略决策、账户权限及资金风险负责。

Myrmeon 采用 [PolyForm Noncommercial License 1.0.0](LICENSE)。随包第三方组件遵循各自的许可证条款。

## 支持项目与版本通知

如果你喜欢 Myrmeon Quant，欢迎在 GitHub 上为项目加星 ⭐。也欢迎提出反馈、研究想法和贡献建议。

如需接收新版本通知，请打开 [GitHub 仓库](https://github.com/linz1900/myrmeon-quant)，选择 **Watch → Custom → Releases**。

[⭐ 在 GitHub 上加星](https://github.com/linz1900/myrmeon-quant) · [查看发行版本](https://github.com/linz1900/myrmeon-quant/releases) · [反馈问题](https://github.com/linz1900/myrmeon-quant/issues)

## 联系我

Myrmeon 的[源码可供非商业使用](LICENSE)。如需商业授权、架构评审或定制部署，请联系 [linjim1900@gmail.com](mailto:linjim1900@gmail.com)。

我正在寻找 Staff Engineer、创始工程师以及 AI 与交易交叉领域的机会。如果你正在打造相关产品，欢迎私信我或发邮件至 [linjim1900@gmail.com](mailto:linjim1900@gmail.com)。

---

<div align="center">
  <strong>Myrmeon Quant</strong><br>
  开发者：<a href="https://github.com/linz90">Linz</a> · <a href="mailto:linjim1900@gmail.com">linjim1900@gmail.com</a><br>
  Copyright © 2026 Linz
</div>
