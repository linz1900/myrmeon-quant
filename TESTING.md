# Testing Myrmeon on Windows

**English** · [简体中文](TESTING_CN.md)

Use [ADR 0009](docs/adr/0009-ledger-forward-recovery.md) for post-write recovery. Repeat the controlled lifecycle with tools/check_desk_funding.py and verify original receipts and balances across cold recovery. New LIVE service recovery and fault injection remain open.

## Paper receipts and strategy stops

Run one prepared contract in an isolated Paper lane. Count bridge methods and native control calls. Check that the post-confirmation view includes the original operation ID and receipt without a separate status request in that round. Verify one fill. Stop the strategy without clicking refresh and check the title, acknowledgement, worker exit and position.

## Refresh after submission

Run `python tools/check_funding_scope.py` and `python tools/check_personal_scope.py`. Count submissions, receipts and balance reads with synthetic IPC. Check terminal receipt reuse, follow-up by original ID on partial completion and immediate Activity reuse after a manual order. Separately test default-off, manual and optional timed refresh on an isolated Paper desktop.

## Paper recovery in the desktop

In a disposable stopped Paper lane, vary matching approvals from zero to one to two. Verify disabled, preselected and explicit selection states respectively. Recheck by original ID and compare approval use, STOP, send generation and send count.

## Choosing a check

Start with a test that exercises the changed behavior. For ledger changes, run the Core suite. For routing or recovery changes, include the gateway and replay tests. For changes that span processes, check the service binaries and run the relevant restart scenarios. Record the revision, toolchain, filters and exit codes. Keep pass, failure, ignored and filtered counts separate.

The examples below cover G01 spot funding. See the [2.3.1 validation report](VALIDATION-2.3.1.md) for results at `29c17a1`. Check `git rev-parse HEAD` and `git status --short` before comparing results.

## Setup

Use an isolated checkout, Rust 1.100.1 as specified in the [toolchain pin](native/rust-toolchain.toml), Windows build tools and a local cache of the locked dependencies. Run the blocks in order from the repository root in one PowerShell session. Check each exit code and stop on failure.

Allow only loopback traffic. Keep production data and real account credentials out of the test environment. Cargo's `--offline` flag only controls dependency resolution.

## Focused G01 checks

```powershell
$env:CARGO_TARGET_DIR = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$common = @('--manifest-path','native/Cargo.toml','--locked','--offline')
$features = 'interval,polymarket-native,capital-controlled-fixtures'
cargo +1.100.1 test @common -p myrmeon-core --test capital_management -- desk_loss_evidence
cargo +1.100.1 test @common -p myrmeon-runtime --features $features --lib -- revolving_exit_with_loss desk_exit_ desk_boundary_requires_ack full_return_preserves_valuation full_split_zero_source service::protection::loss::
```

Confirm both commands select tests and report zero failures. Core checks current risk records, cancellation history and incomplete records during recovery. The simulated service covers journal acknowledgments, revaluation, open positions, loss thresholds, replay and day rollover. These filters cover a subset of the historical Runtime selection and will not reproduce its 249 passes.

## Core, gateway, replay and build checks

```powershell
cargo +1.100.1 test @common -p myrmeon-core --lib --tests
cargo +1.100.1 test @common -p myrmeon-runtime --test gateway_r1_i04_submit --test gateway_r1_i06_stop --test gateway_v2 --test gateway_writer --test mc_replay_equivalence
$services = @('--bin','myrmeon-trading-service','--bin','myrmeon-control','--bin','myrmeon-supervisor')
cargo +1.100.1 check @common -p myrmeon-runtime --features 'interval,polymarket-native' @services
cargo +1.100.1 check @common -p myrmeon-runtime --features $features @services
```

The gateway and replay targets use default features. The two compilation checks cover the service, control client and supervisor with controlled fixtures disabled and enabled. Count overlapping Core tests only once.

## Process tests and cold restarts

Use Python with assertions enabled, `pg8000` and the local exchange simulator's dependencies. Put the PostgreSQL directory containing both `initdb` and `pg_ctl` on PATH. The harness creates a disposable cluster in a temporary directory and connects to a local exchange simulator. Never reuse an existing database or active account directory. Keep the seven controlled debug binaries out of production.

```powershell
$pg = Split-Path (Get-Command initdb.exe -ErrorAction Stop).Source
$other = @('--bin','myrmeon-journal','--bin','myrmeon-reader','--bin','myrmeon-replay','--bin','myrmeon-strategy-worker')
cargo +1.100.1 build @common -p myrmeon-runtime --features $features @services @other
if ($LASTEXITCODE -ne 0) { throw 'Controlled build failed' }
$bins = Join-Path $env:CARGO_TARGET_DIR debug
foreach ($scenario in 'split','activation','lifecycle','late-renewal','expiry') {
    python tools/check_desk_funding.py $bins $pg --scenario $scenario
    if ($LASTEXITCODE -ne 0) { throw "Scenario failed: $scenario" }
}
foreach ($risk in 'account','statistics') {
    python tools/check_desk_funding.py $bins $pg --scenario split --split-risk $risk
    if ($LASTEXITCODE -ne 0) { throw "Split failed: $risk" }
}
```

Check each scenario's PASS lines and exit code. After an interruption, verify that the child processes and temporary database have stopped before removing the test directories. Redact local paths, temporary credentials and account details before sharing logs.

## Desktop funding and risk

With the controlled binaries and disposable PostgreSQL setup above, run `python tools/check_desktop_funding_bridge.py $bins $pg --policies`. Verify original receipts, no posting on out-of-scope or excessive requests, a final balance of 10,000 and zero submitted orders. This script covers the bridge and services only.

For window acceptance, use a separate application identifier, empty configuration and synthetic account. Open Strategy center → Live → Funds & risk. Verify the alias, environment, three amounts and restrictions. Cancel a preview, then check a valid operation, an excessive amount and retrieval by original ID. Record post-restart results. Also test Paper, disconnection, account changes, both languages and narrow windows. Recheck isolation before each confirmation.

Match the runtime script, desktop, bridge and native binaries. Mixed versions may show a receipt without verified balances. In a test environment with Playwright and Chrome, run `python tools/check_funding_scope.py` and `python tools/check_personal_scope.py`. These exercise real components with synthetic IPC. Test Live authority separately with the native `live_desk` filter.

For Paper integration, also build `myrmeon-sim-venue`, `myrmeon-paper-exit` and the Core example `validate_strategy_manifest`. Run `python desktop/bridge/tests/check_paper_funding.py --bin-dir $bins --pg-bin $pg` in the isolated setup above. Check three contract modes, recovery, the original approvals and receipts after restart. See [Paper approvals](docs/adr/0008-paper-capital-approvals.md).
