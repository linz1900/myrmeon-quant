# Myrmeon Desktop (Tauri + React)

## Inspect a request or a public stream

In Settings, check the account connection, current local Service, active STOP and retained orders separately. A history retry can coexist with individual order review. See [lane operations](../docs/lane-operations.md).

## Markets & feeds

For book data, choose a preset or enter a whole number up to the displayed source limit. This controls retained levels per side. It does not change exchange snapshot requests. Use the same depth to find a recording again.

Open **Market data** to compare public recording fields, Backtest, Paper and Live capabilities. A check describes platform support. Open the account link for connection, local service and grant status. A reference-only feed cannot route orders. Select **Setup** on a market. Choose a known symbol or enter the venue identifier. For prediction markets choose a verified question and outcome when available. The verified identifier remains available for bindings without a title.

Choose channels and book depth where offered. **Test connection** is optional. **Start recording** starts only the selected stream. A matching active stream can be located without starting another one. A reader may remain attached after you stop a recording. Refresh the list when automatic refresh is off. Check last receipt and gaps before relying on a recording. If another process replaced the recording, inspect the new task before stopping it.

**Data library** brings together public recordings, Reader sessions and imported records. The time zone is shown on the page. A session span or two receipt timestamps cannot establish uninterrupted coverage. Expand the row to inspect integrity and available detail. **Copy data reference** copies the data description to the clipboard. **Reuse settings** fills a form for a compatible source and leaves recording off until you start it. Keep the existing import revision when moving or restoring a record.

For a stopped public recording, expand the row and confirm **Move to Trash**. Open **Source → Trash** to restore the recording or confirm **Delete permanently** to reclaim storage. Previously copied references may then be unusable. Each action checks the archive identity and revision. A stale confirmation cannot operate on a replacement. Reader history, imported data and order journals are separate.

## Order follow-up

In **My orders**, compare waiting requests by original terms and request ID. Verify the identity before withdrawing a specific request. Missing historical terms stay unavailable. A verified refusal of cancellation can leave an open remainder. Inspect that order and confirm a new cancellation if still authorized. A refusal alone never releases reserved funds. A pending cancellation still requires reconciliation.

Private, local-first desktop workbench. It covers capture, reports, packaged/custom
Backtest submission, strategies and settings. It reads
Python-backed data through a private stdio bridge. It holds no
token, passphrase, grant, database password or account credential.

```
React + TypeScript (src/)
  -> typed Tauri commands (src-tauri/src/lib.rs)
    -> private stdio workbench-api/1 (bridge/workbench_bridge.py)
      -> existing ui/market_capture.py, ui/backtest_client.py, ui/candles.py
      -> existing --local-workbench MCP and native tooling
```

Closing the window stops only the bridge child. Native lanes, Backtest services,
Journal writers and Readers keep running independently.

## 2.5 development behavior

In Strategy Center a dash under Latest means that the available registrations cannot establish a unique newest version. Registration can precede deployment. Use the strategy reference to distinguish otherwise identical labels. A task can succeed with `INCOMPLETE_COVERAGE` or `COVERAGE_UNKNOWN`. Review the data quality and original report before using its result. **Save backtest summary** creates a new Markdown file with the native task and report identities, coverage verdict and counts.

Related reports include matches by strategy or by linked task across pages. Refresh the visible tab after an external edit. A refresh during a pending read can require another refresh after it finishes. Failed pages retain a way back. A report listing can show file-specific problems alongside valid entries. Reopen a changed report to review the new revision. Copy takes the preview body. Save retains the full original Markdown including front matter and requires an unused destination. Canceling a save leaves the preview in place. Experiment links refer to the displayed revision. See [research revisions](../docs/adr/0033-research-revisions.md).

**Emergency STOP** appears on Settings and Manual Live for a registered LIVE account with a validated control target. Check the account ID on the button. This is an owner action across the entire account, including accounts without strategy grants. It requests immediate closure of ordinary new order entry. It does not cancel, liquidate, resume or reset anything. Working orders may still fill. Follow the Service and Gateway indicators separately from local revocation and Journal persistence. A memory-only stop has no restart guarantee.

After a timeout use **Check stop status**. The original receipt describes its own command. Check the current observation, effective command and any conflicting evidence. Treat an unreachable service or a missing acknowledgement as unconfirmed. Keep recovery issues under review even when STOP is active.

**Backtest submission** reserves a command before dispatch. Keep that ID when the response is delayed. Look it up in the unresolved submissions list and use the page controls to find earlier entries. Do not submit a replacement while the result is unknown. After changing a file, ID or binding, register and validate the current inputs again. A one-point snapshot needs a pinned book visible at that exact instant. It cannot establish performance over time.

These controls require matching renderer, host and bridge builds. [Development validation](../VALIDATION-2.5.0.md) describes the fixtures and outstanding desktop checks.

## Requirements

- Windows x64 with WebView2
- Rust 1.100.1 (see `native/rust-toolchain.toml`) and the Visual Studio Build Tools
- Node + pnpm (versions pinned in `desktop/package.json`; `packageManager: pnpm@10.34.9`)
- CPython 3.12 with the dependencies in `mcp/requirements.lock.txt`

## Run

```powershell
$env:MYRMEON_DESKTOP_PYTHON = '<path to python.exe>'
$env:MYRMEON_UI_CAPTURE_ROOTS = '<path to native Raw directories>'   # optional
.\desktop\run-desktop.ps1                 # builds if needed, then opens the window
```

MCP-backed screens use the desktop launcher environment (`MYRMEON_MCP_PRINCIPAL`, `..._STATE_DIR`, `..._GRANT_FILE`,
`..._RESEARCH_CATALOG`, `..._BACKTEST_PRESETS`, `..._CONTROL_CONFIG` and the binary
paths). Without a configured research principal the Capture screen still works and
Research reports a precise refusal instead of inventing data.

`MYRMEON_DESKTOP_BRIDGE` may override the bridge script path; the default resolves
`desktop/bridge/workbench_bridge.py` next to this project.

## Screens

| Screen | Data | Notes |
| --- | --- | --- |
| Market capture | native `myrmeon-market-capture/1` manifests via the existing reader | 4 s refresh, real counters, gaps/reconnects, verified-only history |
| Capture history | complete archive verification, candlesticks (1s/5s/15s/1m/5m) and record preview | candles aggregate the whole verified archive in the selected window, source-time UTC buckets and `available_at_ns` visibility |
| Research | `list_backtest_runs` + report fields and candles for a saved run | records bound to the selected task ID, with partial and edge buckets shown |
| New backtest | packaged example, [registered Spot inputs](#registered-spot-inputs) or custom setup (upload ≤512 KiB, native strategy validation, SPOT target) | durable outbox; unknown effects are polled, never resubmitted; explicit refusal keeps its code |
| Strategies | natively validated versions with manifest digests | read-only; no install, activation or STOP |
| Settings | bridge schema/stage/methods and capture roots | never shows tokens, passphrases, DSNs or account data |

## Registered Spot inputs

In **Strategies → Backtests → New backtest → Custom**, select **Use** on a local Spot dataset with a registered checksum. Choose a single-source Spot version with the same source alias and select a Spot simulation target. Review the dataset ID, version reference, target, time range and capital before **Submit custom backtest**. The tables show **Selected** for active rows. The text fields above them are registration drafts.

Switching the dataset clears the selected strategy. Editing strategy or target fields clears that choice. Selection alone saves no new record. Missing files and unpinned inputs remain visible. Use the existing upload and validation flow for a new input. If a submit reply is lost, check the pending command before starting another run.

## Perpetual order history

In **Strategies → Live trading**, select the account and open **My contracts**. For an additional fixed USD-M strategy choose **Inspect contract** or **Manage**, open **Order history** and select the linked strategy name on an order. **My contracts** returns to the list.

The read-only detail separates margin added and released from realized P&L before and after fill fees. Funding and unrealized changes in the shared position are excluded. A missing original activation or changed registration can prevent verification. Use **Refresh history** if the service and ledger disagree. When the Journal advances as you open **Fills** or **Decisions**, the changed page stays hidden. Refresh checks the original order again and opens the first page of that section. If a later page changes or the stream cannot be verified, start again from Orders. A missing amount does not establish a zero balance. Reading this view needs no additional trading approval.

## Test

```powershell
python -m unittest discover -s desktop\bridge\tests -p "test_*.py" -v
```

## Build

Release builds go through the wrapper. It applies the same mandatory compile-time path remap as
`tools/build_release.ps1` (via `tools/privacy_guard.ps1`), rejects source maps in the Vite bundle,
scans the bundle and the compiled EXE for build-machine paths/secrets, and writes a portable
desktop build record.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File desktop\build-release.ps1
# -SkipInstall to reuse an existing node_modules
```

Tauri 2 does not rename the binary to `productName` and this project does not set
`mainBinaryName`, so `pnpm tauri build --no-bundle` emits `desktop/src-tauri/target/release/app.exe`.
`tools/package_release.ps1` renames it to `desktop/Myrmeon.exe` inside the release ZIP:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools\package_release.ps1 `
  -DesktopExe desktop\src-tauri\target\release\app.exe
```

`pnpm build` alone only creates the `desktop/dist` frontend bundle; it is not a release build.
`desktop/src-tauri/target` and `desktop/dist` are generated and are not committed.

## Strategy center and analysis reports

The main navigation has **Market data**, **Strategies** and **Settings**. Under **Strategies**, use **Library** for definitions and versions, **Backtests** for runs and experiments, and **Reports** for authored analysis. **Paper trading** and **Live trading** retain their separate controls.

Open **Market data → Markets → Local instruments** (also linked from **Settings → General**) and select a listing to check the venue, data timestamp and availability. Expand **Details** for the exact observation time, identifiers and capability checks. **Reload** reads the [local catalog](../LOCAL-CASH.md#local-market-catalog) again. When it changes, the page discards the old selection and queries once more. The page cannot request a run, connect an exchange or change permissions.

**Market data → Imports** manages the [local import register](../LOCAL-CASH.md#retain-and-find-source-fields). A [large Bar import](../LOCAL-CASH.md#large-bar-files) shows one original and one normalized registration after validation, regardless of the number of batches. The **Captures** view remains separate. Under **Backtests → New backtest → Local data**, search by name, symbol, venue or provider. Check the data source and venue on the selected row before choosing **View data** or **Run backtest**. The latter uses the preconfigured strategy. These local results do not enter the submission queue or backtest history. A changed catalog clears the selection. Choose again before running.

Analysis reports are authored Markdown written by the Agent, not a deterministic export. They live under `<MYRMEON_DATA_ROOT>/research-reports/<market>/<timestamp>-<topic>.md` (default root `%LOCALAPPDATA%\Myrmeon\data`), start with YAML front matter (`title`, `strategy_id`, `strategy_version`, `market`, `task_ids`, `created_at`, `author`) and are read-only in the desktop app: the bridge lists and reads only `*.md` files inside that directory (no arbitrary paths), and renders them in-app. The agent rules for writing them are in `AGENTS.md` and `mcp/skills/myrmeon-parent/SKILL.md`; concise findings go to `<data root>/research-memory/`.
