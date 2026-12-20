# Myrmeon Windows 测试指南

[English](TESTING.md) · **简体中文**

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
