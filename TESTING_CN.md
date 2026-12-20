# Myrmeon Windows 测试指南

[English](TESTING.md) · **简体中文**

新写入后的恢复遵循 [ADR 0009](docs/adr/0009-ledger-forward-recovery_CN.md)。用 tools/check_desk_funding.py 重跑受控生命周期，核对冷恢复前后的原回执与余额。新增 LIVE 服务恢复和故障注入仍待验证。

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
