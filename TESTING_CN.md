# Myrmeon Windows 测试指南

[English](TESTING.md) · **简体中文**

**2.4.0** · 在 native 运行 `cargo test -p myrmeon-runtime --features polymarket-native,interval,candle --lib polymarket`。策略结束时订单可能仍在挂单。已确认挂单后没有新成交属正常情况。若结果待核对，请先在交易所查看挂单、成交和历史委托，避免重复提交。空查询不能单独证明撤销。Polymarket 可在 service-status.faults.jsonl 查看回执分类 TIMEOUT、DISCONNECTED、INVALID_RESPONSE、READ_ERROR、NO_RESPONSE_HANDLE 或 HTTP 状态与连接复用标记。网络异常不能单独证明 IP 被拦截。本次未新增全局锁或自动重发。

使用受控构建和独立 PostgreSQL 运行 `python -B tools/check_personal_resume.py <bin_dir> <pg_bin> --candidate-switch`。确认恢复前后没有发单，再加 `--fault late-stop` 验证后续紧急停止仍然生效。分别用 Windows PowerShell 和 PowerShell 7 执行解压包内的 Python 环境检查。

**现金策略进程回归** · Windows 使用启用 polymarket-native 和 capital-controlled-fixtures 的受控构建、临时 PostgreSQL 和含测试依赖的桌面 Python 环境。运行 `python -B tools/check_desk_prediction_worker.py <bin_dir> <pg_bin>` 核对本机模拟端单笔签名 GTC 及回执。运行 `python -B tools/check_desk_funding.py <bin_dir> <pg_bin> --scenario activation --worker-file examples/custom-strategy/inventory_target.py`，再换成编译的 inventory-target.exe。省略 --worker-file 验证丢失回执及恢复。

**订单历史和合同生成** · 用 Chrome 和模拟 IPC 运行 tools/check_personal_scope.py 和 tools/check_funding_scope.py。用原生 account_activity_pages 测试验证 25 条分页边界，包括 25 条请求后的策略订单。检查快照恢复、回放和切换账户。通过 MCP 测试发现运行 mcp/tests/test_generate_contract.py，设置 MYRMEON_MCP_REPLAY_BIN 后运行 tests/test_custom_worker_template.py。使用临时收件箱验证[草稿示例](docs/contract-generator_CN.md)。

手动订单默认确认后立即提交，只有勾选延迟提交的 GTC 订单显示截止时间。修改截止时间保留勾选。TypeScript 和离线 Chrome 测试通过，覆盖 16 像素复选框、显隐、草稿修改和订单类型切换。仅更新源码。

行情订阅成功曾显示为错误，并要求手动重新检查。现在桌面自动请求新的订单预检，保留最终提交确认。TypeScript 与离线 Chrome 测试通过，覆盖订单参数不变、新编号、普通提示、不自动发单和切换账户后的迟到响应。用户已在上一预览版确认 Polymarket 成交。本次界面改动尚未部署。

市场登记原先在三秒后停止查询，可能未取回后台核验结果。桌面启动器现在在原有效期内最多查询 30 秒，并返回最后已知阶段。tests/personal_market.py 八项测试通过，包括延迟核验不发单。仅限预览，真实市场登记尚待验证。

启动器合成测试覆盖 Binance 两类产品、费率变化、较低上限和响应不匹配。运行 tools/check_personal_scope.py 验证 Polymarket 刷新后替换旧步长和费率。

验证策略可选费率使用 `tests/launcher_native.py BIN_DIR CONTROL_EXE` · `tools/check_personal_contract.py BIN_DIR PG_BIN --venue polymarket`

## 发单与恢复

使用临时 PostgreSQL 和本地模拟交易所。在受控构建下运行 `tools/check_personal_gtc.py BIN_DIR PG_BIN` 验证无 Reader 的限价单，运行 `tools/check_waiting_journal.py BIN_DIR PG_BIN` 验证依赖行情时的日志中断。每个限价单样例只成交一次，断库与撤回场景不发单。

Polymarket 使用只含 Reader、Service、Supervisor、Control 和 Journal 五个程序的独立目录。运行 `python tools/check_owner_claims.py BIN_DIR PG_BIN --personal --no-reader`。Reader 仅离线提供市场元数据，不建立行情会话。重复提交只能发送和成交一次。

运行 `tools/check_supervised_execution.py --bin-dir BIN_DIR --pg-bin PG_BIN` 和 `tools/check_prediction_recovery.py --bin-dir BIN_DIR --pg-bin PG_BIN` 核对策略触发、原生网关和结算。隔离回调需[直接运行解释器](docs/python-worker-isolation.md)。崩溃场景先暂缓链上确认并验证服务就绪，再确认原订单。没有触发信号的 Worker 只能证明激活成功。

## 2026-12-21 · 服务状态与账户隔离

运行 `tools/check_funding_scope.py`、`node tools/check_funding_returns.cjs` 和 `python -m unittest discover -s desktop/bridge/tests`。候选版通过 17 项浏览器场景、18 项数值检查和 108 项桥接测试。独立 Tauri 资金页显示两项合成策略合计 6.25，切至数据不完整的分账后显示横线。选择并刷新隐藏标识的真实账户后，页面同时提示 PostgreSQL 和旧配置问题。桌面使用只读适配器。独立原生凭据读取验证了认证成功、两端余额一致、挂单和持仓均为空。

在受控运行时包含默认忽略的 `v06_history_curve`。Windows 调试构建按 0 / 100 / 1,000 / 10,000 张已完成订单、每单一笔成交、另有三项在途责任测量。普通状态查询中位数依次为 216 / 227 / 245 / 219 微秒（各 40 次），历史核算为 259 / 352 / 1,484 / 15,511 微秒（各 5 次）。仅测状态处理函数。[决策](docs/adr/0014-status-history.md)

## Polymarket 个人本金与恢复

在仓库根目录运行前 3 条命令，在 native 目录运行最后 2 条。仅用合成账户。

```text
python -I -B -m unittest discover -s desktop/bridge/tests -p test_funding_bridge.py
python -I -B -m unittest discover -s tests -p "test_desk*.py"
python tools/check_funding_scope.py
cargo +1.100.1 test --offline --locked -p myrmeon-core --test capital_management --test prediction_redemption --test personal_request --test prediction_budget
cargo +1.100.1 test --offline --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures operator_sim::
```

核对有效合同追加被拒、原回执可查、重复兑付不重复记账、外部占用限制可分金额、未知差额不划拨、旧服务只读。另用当前时钟和合成账户在隔离桌面核对超额及额度内预览。

## 模拟账户回执与停止策略

在隔离模拟通道运行预备合同一次。记录每个桥接方法与原生控制调用。确认提交后的一次资金读取包含原操作号与回执，同一轮没有独立的回执请求。核对只成交一次。停止策略，不点击刷新，确认标题、回执、工作进程退出和持仓。

## 提交后刷新

运行 `python tools/check_funding_scope.py` 和 `python tools/check_personal_scope.py`。使用模拟 IPC 统计提交、回执和资金读取次数。验证终态不重复核对、部分完成按原号查询，以及立即打开交易记录可复用手工订单查询。桌面另测默认关闭、手动刷新和自选间隔，使用隔离模拟账户。

## 桌面模拟恢复

在已停止的临时模拟通道依次配置零、一、两份匹配审批，验证禁用、自动选中和手选。按原号查回后对比审批消耗、STOP、发送代次与发送数。

## 如何选择验证范围

先运行直接覆盖改动行为的用例。修改账本时运行 Core 测试，修改路由或恢复逻辑时加跑网关与重放测试。跨进程改动还应检查服务程序的构建并运行相关重启场景。记录提交、工具链、筛选条件和退出码，分别统计通过、失败、忽略和筛除项。

## 环境准备

以下以 G01 现货资金划拨为例。

在 Windows 的独立源码副本根目录用 PowerShell 运行。历史结果见 [2.3.1 验收记录](VALIDATION-2.3.1_CN.md)。如需对照当时的行为，使用提交 `29c17a1`。先检查 `git rev-parse HEAD` 和 `git status --short`。

使用符合 [工具链配置](native/rust-toolchain.toml) 的 Rust 1.100.1 工具链、Windows 编译环境和已缓存的锁定依赖。以下命令共用同一个会话，每步检查退出码，失败时先停止。Cargo 的 `--offline` 只控制依赖解析。请在无真实账户凭据、无生产数据且只允许回环通信的测试环境中执行，保留独立的构建和临时目录。

## 先检查修复点

```powershell
$env:CARGO_TARGET_DIR = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$common = @('--manifest-path','native/Cargo.toml','--locked','--offline')
$features = 'interval,polymarket-native,capital-controlled-fixtures'
cargo +1.100.1 test @common -p myrmeon-core --test capital_management -- desk_loss_evidence
cargo +1.100.1 test @common -p myrmeon-runtime --features $features --lib -- revolving_exit_with_loss desk_exit_ desk_boundary_requires_ack full_return_preserves_valuation full_split_zero_source service::protection::loss::
```

确认每个测试目标都命中用例，且失败数为零。核心检查当前风控记录、撤单历史和恢复时的不完整记录。模拟服务检查资金日志确认、重新估值、持仓与阈值限制、重放和跨日处理。这里给出的是重点筛选，不能据此重算历史 Runtime 的 249 项通过数。

## 扩大检查范围

```powershell
cargo +1.100.1 test @common -p myrmeon-core --lib --tests
cargo +1.100.1 test @common -p myrmeon-runtime --test gateway_r1_i04_submit --test gateway_r1_i06_stop --test gateway_v2 --test gateway_writer --test mc_replay_equivalence
$services = @('--bin','myrmeon-trading-service','--bin','myrmeon-control','--bin','myrmeon-supervisor')
cargo +1.100.1 check @common -p myrmeon-runtime --features 'interval,polymarket-native' @services
cargo +1.100.1 check @common -p myrmeon-runtime --features $features @services
```

网关和重放测试使用默认功能。分别保存每个目标的通过、失败、忽略和筛除数。重点测试与扩大检查存在重叠。编译检查只验证构建。

## 独立进程与冷重启

准备启用断言的 Python 测试环境，安装 `pg8000` 和本地模拟交易所所需依赖。将 PostgreSQL 工具目录加入 PATH，确保 `initdb` 和 `pg_ctl` 在同一目录。脚本在临时目录初始化一次性数据库并连接本地模拟交易所。不得连接已有数据库、复用运行中的账户目录或将受控调试程序装入正式环境。

```powershell
$pg = Split-Path (Get-Command initdb.exe -ErrorAction Stop).Source
$other = @('--bin','myrmeon-journal','--bin','myrmeon-reader','--bin','myrmeon-replay','--bin','myrmeon-strategy-worker')
cargo +1.100.1 build @common -p myrmeon-runtime --features $features @services @other
if ($LASTEXITCODE -ne 0) { throw '受控构建失败' }
$bins = Join-Path $env:CARGO_TARGET_DIR debug
foreach ($scenario in 'split','activation','lifecycle','late-renewal','expiry') {
    python tools/check_desk_funding.py $bins $pg --scenario $scenario
    if ($LASTEXITCODE -ne 0) { throw "场景失败：$scenario" }
}
foreach ($risk in 'account','statistics') {
    python tools/check_desk_funding.py $bins $pg --scenario split --split-risk $risk
    if ($LASTEXITCODE -ne 0) { throw "拆分失败：$risk" }
}
```

按场景核对 PASS 行和退出码。若中断，先核实测试子进程和临时数据库已停止，再清理本次专用目录。记录复核所用提交、工具链和筛选条件，分享结果时移除本机路径、临时凭据及账户信息。

## 桌面资金与风控

沿用上面的受控程序和临时 PostgreSQL 环境，运行 `python tools/check_desktop_funding_bridge.py $bins $pg --policies`。确认每步使用原回执、超限或越权请求无资金变动、余额回到 10,000、交易对端没有收到订单。此脚本只测试桥接和服务。

窗口验收另行进行。使用独立应用标识、空配置和合成账户。打开策略中心 → 实盘交易 → 资金与风控，核对账户别名、环境、三项金额和限制。先取消预览，再验证合法操作、超限拒绝和按原号查回执。记录重启后的结果，另测模拟入口、断线、切换账户、中英文和窄窗口。每次确认前检查仍在隔离环境。

配套构建运行脚本、桌面、桥接和原生程序。混用版本时即使回执可读，余额也可能无法核验。使用已安装 Playwright 和 Chrome 的测试环境，运行 `python tools/check_funding_scope.py` 和 `python tools/check_personal_scope.py`。这些用例运行真实组件与合成 IPC。实盘权限边界另用原生 `live_desk` 定向测试。

模拟联验另构建 `myrmeon-sim-venue`、`myrmeon-paper-exit` 和 Core 的 `validate_strategy_manifest` 示例。在上面的隔离环境中运行 `python desktop/bridge/tests/check_paper_funding.py --bin-dir $bins --pg-bin $pg`。核对三个合同模式、恢复、原审批及重启后的回执。见[模拟资金审批](docs/adr/0008-paper-capital-approvals_CN.md)。

## 2026-12-21 · 本人风控首批验证

基于 `6ad9c8a` 的独立未发布候选，公开 2.3.1 验收范围保持原记录。 [ADR-0011](docs/adr/0011-owner-loss-controls.md)

在 `native` 目录执行以下 Windows 定向回归。查看撤权后修改是否发送订单，并分别核对触发锁在重放和独立恢复后的状态。[验证范围](VALIDATION-2.3.1_CN.md#owner-controls)

```powershell
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- operator_sim:: protection::loss::tests:: --test-threads=1
```

## 2026-12-21 · 动态撤单与收益核验 · 未发布

在 native 下用模拟写入端运行。

```powershell
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- desk_owner_cancel --test-threads=1
cargo test --offline --locked -p myrmeon-core --test capital_management
```

两个市场各覆盖有效、到期、撤权、续期四种本人逐单撤单及一次自动撤单。模拟写入端按原订单号各收到一次，日志确认前收到零次。本人重复请求不重复发送，旧修订、错误合同和错误主体被拒。无租约时组合预检未放行，自动退场须先后确认退场记录和撤单意图。

再从仓库根目录运行 `python -B -m unittest discover -s desktop/bridge/tests -p "test_funding*.py"`，核对 POL、pUSD 与缺失收益证据。

## 2026-12-21 · 成交排序与 Windows 回归

在 native 下运行前两条，回到仓库根目录运行后两条。比较反序哈希及日志序号 2 和 10。

```powershell
cargo test --offline --locked -p myrmeon-core --jobs 2 -- --test-threads=2
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- polymarket::transport:: polymarket::receipt:: --test-threads=1
python -I -B -m unittest discover -s desktop/bridge/tests
node desktop/tests/check_funding_form.cjs
```

跨轮、跨订单实时到达顺序与已消耗 FIFO 批次的追溯修正仍未解决。未证明所有到达顺序下的本金占额一致。

## 同一 Grant 续期后的撤单（未发布）

续期曾导致旧挂单无法撤销。核心保留原授权代次，运行时核对订单、执行标识、分账和当前合同。续期确认前不可撤单，确认后本人可撤销原单，旧策略无权自动撤单或开仓。现货与预测市场模拟测试均回放了续期日志，从检查点恢复内核，两次语义摘要一致，撤单仅发送一次。完整进程重启和合同替换尚未验证。

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures desk_owner_cancel -- --test-threads=1` (在 native 目录运行).

## 归档未交易的 Polymarket 旧服务 · 未发布

凭据隔离测试通过 40 项，忽略 1 项。覆盖写入者占用、证据缺失、非空挂单或持仓、另一账户保留、旧版本拒绝和新版本独立审批后取得租约。未对真实账户执行向导归档。

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures credentials:: -- --test-threads=1` (在 native 目录运行) [ADR-0013](docs/adr/0013-polymarket-handoff.md)

9149856 的到期测试首次失败。诊断复跑观察到普通归还被拒、状态不变、显式退出成功。修订后的测试在对比状态前等待授权到期事实持久化，分别报告拒绝结果与变化字段。首次失败未能区分两项断言。

## Windows 停机报告轮询

Windows 临时拒绝读取 supervisor-report.json 导致停机核对中断。启动器在现有时限内只重读报告，核对启动编号与命令编号。测试清理遇到已退出的模拟进程时不再掩盖首个异常。 启动器身份检查 6 项通过。USD-M 冷恢复、模拟成交与停机复跑通过。Windows 上分段执行 accept.py 的 54 组，数据库为 PostgreSQL 16.15，原包记录为 17.12。最后 12 组使用修正后的启动器及同一批原生程序。到期场景确认已持久到期后显式退出成功。浏览器 16 项、手工恢复 15 项、Tauri 接口 5 项通过。候选未安装。
