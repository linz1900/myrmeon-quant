# Testing Myrmeon on Windows

**English** · [简体中文](TESTING_CN.md)

**2.4.0** · From native run `cargo test -p myrmeon-runtime --features polymarket-native,interval,candle --lib polymarket`. A strategy can finish while an order remains open. A live acknowledgement without further fills is normal. If the order result is unknown, check open orders, fills and order history on the exchange before resubmitting. An empty lookup alone cannot prove cancellation. For Polymarket, inspect the reply field in service-status.faults.jsonl for TIMEOUT, DISCONNECTED, INVALID_RESPONSE, READ_ERROR, NO_RESPONSE_HANDLE or HTTP status and connection reuse. A network failure alone cannot identify an IP block. No global lock or automatic resend was added.

Use the controlled build and isolated PostgreSQL for `python -B tools/check_personal_resume.py <bin_dir> <pg_bin> --candidate-switch`. Expect zero order posts. Repeat with `--fault late-stop` to verify a later emergency stop wins. Run the extracted Python environment probe with Windows PowerShell and PowerShell 7.

**Cash worker regression** · On Windows use a controlled build with polymarket-native and capital-controlled-fixtures, a disposable PostgreSQL installation and the desktop Python environment with test dependencies. Run `python -B tools/check_desk_prediction_worker.py <bin_dir> <pg_bin>` for one signed loopback GTC order and the ACK. Run `python -B tools/check_desk_funding.py <bin_dir> <pg_bin> --scenario activation --worker-file examples/custom-strategy/inventory_target.py` and repeat with the compiled inventory-target.exe. Omit --worker-file for the dropped reply and recovery scenario.

**Order history and contract generation** · Run tools/check_personal_scope.py and tools/check_funding_scope.py with Chrome and synthetic IPC. Verify 25-row page boundaries in the native account_activity_pages test, including a strategy order after 25 requests. Check snapshot restore, replay and account changes. Run mcp/tests/test_generate_contract.py under MCP discovery and tests/test_custom_worker_template.py with MYRMEON_MCP_REPLAY_BIN set. Verify the [draft example](docs/contract-generator.md) with a temporary inbox.

Manual tickets default to immediate submission after confirmation. Only delayed GTC tickets show a deadline. Editing the deadline preserves consent. TypeScript and offline Chrome checks passed for the 16 px checkbox, visibility, draft changes and order type switches. Source only.

Market subscription success previously appeared as an error and required another manual review. The desktop now requests a fresh order preview and waits for explicit submission. TypeScript and offline Chrome checks passed for unchanged order terms, a fresh ID, neutral status, no automatic submission and late account responses. The user confirmed a Polymarket fill on the previous preview. This UI change has not been deployed.

Market registration stopped polling after three seconds and could leave a completed check uncollected. The desktop launcher now polls for up to 30 seconds within the original expiry and reports the last known stage. Eight tests in tests/personal_market.py passed, including delayed verification without order submission. Preview only, live registration unverified.

Check both Binance products, a changed fee, a lower cap and mismatched responses in the synthetic launcher test. Verify that refreshing a Polymarket ticket replaces the old tick and rate with tools/check_personal_scope.py.

Check optional strategy fees with `tests/launcher_native.py BIN_DIR CONTROL_EXE` · `tools/check_personal_contract.py BIN_DIR PG_BIN --venue polymarket`

## Dispatch and recovery

Use disposable PostgreSQL and synthetic loopback peers. With controlled binaries, run `tools/check_personal_gtc.py BIN_DIR PG_BIN` without a Reader and `tools/check_waiting_journal.py BIN_DIR PG_BIN` with a required quote. Expect one fill per GTC case, no duplicate posts, and zero posts during the outage and withdrawal case.

For Polymarket, use a separate directory containing just the Reader, Service, Supervisor, Control and Journal binaries. Run `python tools/check_owner_claims.py BIN_DIR PG_BIN --personal --no-reader`. The Reader executable supplies claim metadata offline. No Reader session starts. A duplicate request must produce a single post and fill.

Run `tools/check_supervised_execution.py --bin-dir BIN_DIR --pg-bin PG_BIN` and `tools/check_prediction_recovery.py --bin-dir BIN_DIR --pg-bin PG_BIN` for strategy signals, native transport and settlement. Use a [direct interpreter](docs/python-worker-isolation.md) for isolated callbacks. In the crash case, require service readiness while finality is withheld and verify the original order after finality. Treat an active Worker with no trigger as activation evidence only.

Run `python tools/check_personal_scope.py` with Chrome and desktop dependencies. After a simulated submission, verify Activity, Agent proposals, Import contract and Order show their own content with a single confirmation.

Run `python -B -m unittest discover -s desktop/bridge/tests -p test_contract_funding.py` for the synthetic first-transfer and recovery cases. On desktop, verify that an existing book shows zero transfer even after a loss. Inspect the original receipt after an interrupted confirmation. Check worker status independently of contract persistence.

For the controlled expiry case run `python tools/check_desk_funding.py BIN_DIR PG_BIN --scenario expiry`. During the short acknowledgement interval verify that the expired grant cannot fund a book. Require a durable projection before explicit exit and verify the original balance and zero orders.

**Account and risk checks** · Run the bridge suite below and filter the controlled runtime library tests by `risk_dispatch_`. Verify one cancel, a protected sell, a simulated claim exit, STOP before dispatch, loss of the writer lease and replay without resending. Run `live_journal_commits_durable_prefix_through_mature_pg_client` only against a disposable PostgreSQL cluster with `MYRMEON_TEST_PG_*` settings. Require the `LIVE_PG` marker. The test changes the first envelope while retaining the boundary ID. A skipped database test gives no database evidence.

**Journal outage** · Run `python tools/check_journal_idle.py BIN_DIR PG_BIN` with controlled binaries and a temporary database. A 66 s idle period kept the same session. STOP closed the gateway while PostgreSQL was down. After restart the same service persisted the event without submitting orders. This covers a controlled Spot service only.

## 2026-12-21 · Status and account isolation

Run `tools/check_funding_scope.py`, `node tools/check_funding_returns.cjs` and `python -m unittest discover -s desktop/bridge/tests`. The candidate passed 17 browser cases, 18 arithmetic checks and 108 bridge tests. The isolated Tauri funding page showed 6.25 for two synthetic strategies and a dash after switching to an incomplete book. Selecting and refreshing the masked real account showed both PostgreSQL and legacy configuration notices. The desktop used a read-only adapter. A separate native credential read verified authentication, matching balances and empty open orders and positions.

Run `v06_history_curve` with ignored tests enabled in the controlled runtime. Windows debug medians in microseconds for 0 / 100 / 1,000 / 10,000 completed orders, one fill each and three active obligations, were 216 / 227 / 245 / 219 for status (40 samples each) and 259 / 352 / 1,484 / 15,511 for historical reporting (5 each). These measure the status handler only. [Decision](docs/adr/0014-status-history.md)

## Polymarket personal principal and recovery

Run the first three commands at the repository root and the last two under native. Use synthetic accounts only.

```text
python -I -B -m unittest discover -s desktop/bridge/tests -p test_funding_bridge.py
python -I -B -m unittest discover -s tests -p "test_desk*.py"
python tools/check_funding_scope.py
cargo +1.100.1 test --offline --locked -p myrmeon-core --test capital_management --test prediction_redemption --test personal_request --test prediction_budget
cargo +1.100.1 test --offline --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures operator_sim::
```

Check active top-up refusal, original receipts, redemption deduplication, external holds, unattributed differences and read-only fallback. Verify over-limit and in-limit previews separately in an isolated desktop with a current test clock.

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

## 2026-12-21 · First owner protection checks

Independent unreleased candidate following `6ad9c8a`. Published 2.3.1 retains its original validation scope. [ADR-0011](docs/adr/0011-owner-loss-controls.md)

Run the targeted Windows regression below from `native`. Check order sends after revocation and verify lock state after replay and independent recovery. [Validation scope](VALIDATION-2.3.1.md#owner-controls)

```powershell
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- operator_sim:: protection::loss::tests:: --test-threads=1
```

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

Run from native using the simulated writer.

```powershell
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- desk_owner_cancel --test-threads=1
cargo test --offline --locked -p myrmeon-core --test capital_management
```

Each market covered personal cancellation while active, expired, revoked and renewed, plus automatic cancellation. The simulated writer received each original order ID once and nothing before acknowledgement. Personal redelivery did not send again. Stale revisions, wrong contracts and wrong principals failed. Group readiness stayed false without a lease. Automatic cancellation waited for both journal acknowledgements.

Then from the repository root run `python -B -m unittest discover -s desktop/bridge/tests -p "test_funding*.py"` for POL, pUSD and missing evidence.

## 2026-12-21 · Fill ordering and Windows regression

Run the first two commands under native and the last two at repository root. Check reversed hashes and log indices 2 and 10.

```powershell
cargo test --offline --locked -p myrmeon-core --jobs 2 -- --test-threads=2
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- polymarket::transport:: polymarket::receipt:: --test-threads=1
python -I -B -m unittest discover -s desktop/bridge/tests
node desktop/tests/check_funding_form.cjs
```

Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

## Cancellation after Grant renewal (unreleased)

Renewal previously stranded resting orders. The core retains the original Grant generation. The runtime checks the order, execution ID, allocation and current contract. Cancellation waits for renewal acknowledgement. The owner can then cancel the original order without restoring automated cancellation or trading rights. Spot and prediction simulations replayed the renewal journal, restored the core from a checkpoint, matched both semantic digests and cancelled once. Full process restart and contract replacement remain unverified.

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures desk_owner_cancel -- --test-threads=1` (run in native).

## Archive an unused Polymarket service · unreleased

Isolated credential tests passed 40 with one ignored. Coverage includes an occupied writer, unavailable observations, nonempty orders or positions, retention of the other account, old revision rejection and an independently approved new lease. The wizard has not been run against a real account.

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures credentials:: -- --test-threads=1` (in native) [ADR-0013](docs/adr/0013-polymarket-handoff.md)

The expiry check failed once on 9149856. A diagnostic rerun observed a blocked ordinary return with no state change and a successful explicit exit. The revised test waits for durable grant expiry before comparing projections and reports refusal and state differences separately. The original failure did not identify which assertion failed.

## Windows shutdown report polling

A temporary sharing violation on supervisor-report.json interrupted shutdown observation. The launcher now retries only the read within its existing deadline and verifies launch and command IDs. A test supervisor that already exited no longer masks the first error during cleanup. Six launcher identity checks passed. The USD-M restart, synthetic fill and shutdown rerun passed. All 54 accept.py stages ran in segments on Windows with PostgreSQL 16.15. The original package reported PostgreSQL 17.12. The final 12 stages used the corrected launcher and the same native build. The expiry case passed with durable expiry and explicit exit. Browser checks passed 16, manual replay passed 15 and Tauri IPC passed 5. This is an uninstalled candidate.


## Desktop account setup and connectivity

From a clean profile, test both languages and narrow widths. Verify the saved and inherited proxy routes, TLS errors and stale balances. With a synthetic account, click Authorize trading without any form, restart, verify the permission, revoke and authorize again. Check a new credential revision does not inherit the old permission. Test first order and contract reviews on both venues, one registered service, no order on authorization, and no repeated account approval. Verify a strategy without a funded Grant cannot spend cash. Check duplicate replay and existing funded contract activation separately.
