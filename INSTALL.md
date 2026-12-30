# Install and operate Myrmeon on Windows x64

## Before switching a local build

Close the previous desktop normally. An active installation writer can prevent switching even when its order gateway is stopped. Check the original supervisor and durable shutdown result. Preserve the existing configuration, PostgreSQL data, original order identities and outstanding reservations. Never treat a missing process as proof of a completed drain.

After switching, compare the selected slot, package digest, desktop shortcut and running executable. Check the current Service separately. Opening the desktop is not a request to resume trading. See [account handoff](docs/live-account-upgrades.md) and [troubleshooting](TROUBLESHOOTING.md).

## Install and connect from an Agent

Before a first installation or upgrade, read this guide from the target package. Confirm the intended workflow, workspace and existing installation. For upgrades, check [migration](docs/MIGRATION.md) before changing files. Preserve the original Journal and account history.

For connected Paper or Live, ask how the operator wants to run PostgreSQL 16. Offer [managed startup and recovery](docs/postgres-service.md) through Windows Services, Linux systemd or macOS launchd on the database host, or Docker Compose for a new deployment. Manual startup and an approved externally managed server remain options. Explain the proposed changes and get explicit approval before installing or changing a service, starting it, or changing boot or recovery settings. Leave existing settings intact if the operator declines. The desktop package targets Windows x64.

When asked to install, look for an existing Myrmeon installation before downloading. Use the existing operator-selected installation prefix and workspace. The default prefix is `%LOCALAPPDATA%\Myrmeon\installation`. If the requested version is already active and its fixed `start-mcp.ps1` exists, reuse it. Otherwise, download the Windows ZIP and its SHA-256 file from [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases), verify the hash, then extract a temporary copy to run `scripts/install_release.ps1 -PackagePath $myrZip -Prefix $myrPrefix`. Use the returned `install_dir` as `$myrProgram` for Python and workspace setup, and `mcp_launcher` for connecting. Reuse the same prefix when upgrading or rolling back.

Reuse a compatible Python environment and initialize the workspace as described below. When the operator asks to install and enable local research, pass `-Initialize -EnableLocalResearch` once. If the workspace already exists, pass only `-EnableLocalResearch`. The request to enable research is the operator's confirmation. Register only the clients the operator requested. A second client can reuse the same launcher, Python and workspace. If a client already has a conflicting `myrmeon` entry, review it and preserve its user-defined permissions. With the absolute paths from installation:

```powershell
$launcher = Join-Path $myrPrefix 'start-mcp.ps1'
$shellExe = (Get-Command powershell.exe -ErrorAction Stop).Source
$launchArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $launcher,
    '-Python', $myrPython, '-ConfigRoot', $myrConfig, '-DataRoot', $myrData,
    '-Principal', 'local-research')
# Append -StorageConfig and its absolute path if this workspace uses an explicit storage file.
codex mcp add myrmeon -- $shellExe @launchArgs
claude mcp add --transport stdio --scope user myrmeon -- $shellExe @launchArgs
```

Run only the applicable registrations. Other local stdio clients can use the same command and arguments. Verify MCP initialization and tool discovery in each requested client. For a research-enabled workspace verify `get_session_context {}`, the expected principal and workspace, parent_ready, and the research and data grants. Skip inventory and backtests unless requested. Tool discovery alone does not verify research access. Client registration leaves Myrmeon's existing grants and trading approvals in place.

## Choose what to install

| What you want to do | Which steps you need |
| --- | --- |
| Run native Replay from the command line | Verify and extract the Windows ZIP, then use `myrmeon-replay` with recorded data. Read the native runtime requirements. |
| Use the desktop workbench or an Agent for research and Backtest | Verify and extract the ZIP, prepare Python, initialize a workspace and connect the workbench or MCP. PostgreSQL can be left unconfigured for this workflow. |
| Run connected Paper or Live | Set up the workspace and a PostgreSQL 16 database for the Journal. Follow the operating guide to prepare the lane. Live uses a separate local operator review and authorization. |
| Upgrade or reinstall an existing deployment | Follow [Migration](docs/MIGRATION.md). Reuse the existing workspace configuration and, for connected lanes, its Journal database and recovery state. |

Choose the path that matches the work you want to do now. You can configure connected Paper or Live later. [Requirements by component](REQUIREMENTS.md) · [Run a research sample or prepare a lane](docs/lane-operations.md)

## Inspect and select paths

Run as the Windows user who will operate Myrmeon. Reuse compatible runtimes. The paths below are examples for a new workspace. Existing users should keep their configured paths. Historical data, database storage, Python and application state can live on other volumes. Set `$myrZip` to the actual downloaded file.

```powershell
Get-CimInstance Win32_OperatingSystem | Select-Object BuildNumber, OSArchitecture
Get-PSDrive -PSProvider FileSystem

$myrHome = Join-Path $env:LOCALAPPDATA 'Myrmeon'
$myrConfig = Join-Path $myrHome 'config'
$myrData = Join-Path $myrHome 'data'
$myrVenv = Join-Path $myrHome 'python312'
$myrZip = (Get-Item -LiteralPath (Read-Host 'Full path to the downloaded Myrmeon ZIP')).FullName
$myrProgram = Join-Path (Join-Path $myrHome 'installation') ([IO.Path]::GetFileNameWithoutExtension($myrZip))
Get-FileHash -LiteralPath $myrZip -Algorithm SHA256
```

Compare that hash with the checksum for the same ZIP on [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases). The executables are unsigned. Choose a new program directory before extracting.

```powershell
if (Test-Path -LiteralPath $myrProgram) { throw 'Choose a new program directory' }
Expand-Archive -LiteralPath $myrZip -DestinationPath $myrProgram
if (-not (Test-Path -LiteralPath "$myrProgram/RELEASE-MANIFEST.json")) {
    $roots = @(Get-ChildItem -Directory -LiteralPath $myrProgram | Where-Object {
        Test-Path -LiteralPath (Join-Path $_.FullName 'RELEASE-MANIFEST.json') -PathType Leaf
    })
    if ($roots.Count -ne 1) { throw 'Expected one Myrmeon package root' }
    $myrProgram = $roots[0].FullName
}
if (Test-Path -LiteralPath "$myrProgram/SHA256SUMS") {
    foreach ($line in Get-Content -LiteralPath "$myrProgram/SHA256SUMS") {
        $expected, $relative = $line -split '  ', 2
        $item = Join-Path $myrProgram $relative
        if ((Get-FileHash -LiteralPath $item -Algorithm SHA256).Hash -ne $expected) {
            throw "File mismatch $relative"
        }
    }
} else {
    $manifest = Get-Content -Raw -Encoding UTF8 -LiteralPath "$myrProgram/PACKAGE-MANIFEST.json" | ConvertFrom-Json
    foreach ($row in $manifest.files) {
        $item = Join-Path $myrProgram $row.path
        if ((Get-Item -LiteralPath $item).Length -ne $row.size -or
            (Get-FileHash -LiteralPath $item -Algorithm SHA256).Hash -ne $row.sha256) {
            throw "File mismatch $($row.path)"
        }
    }
}
& "$myrProgram/bin/myrmeon-control.exe" --version
```

## Prepare the Python environment

Use x64 CPython 3.12. The preparation script returns the selected venv's Python path after checking the dependency lock and `pip check`. Pass `-Python` to use a compatible venv on another volume, or `-VenvPath` to select an existing Myrmeon venv. With neither parameter it checks the active venv and the Myrmeon default.

```powershell
$myrPython = & "$myrProgram/scripts/Prepare-MyrmeonPython.ps1" -VenvPath $myrVenv
```

If the required runtime or dependencies are missing, install x64 CPython 3.12 only if none is available and authorize dependency installation into a dedicated venv. Add `-Python` with the path to an existing base interpreter if the launcher cannot discover it. Add `-WheelDirectory` to install from a local wheel cache. The script installs dependencies only into a new venv or one it previously created. MCP and the Tauri desktop share the returned interpreter. [Requirements](REQUIREMENTS.md) · [Troubleshooting](TROUBLESHOOTING.md)

```powershell
$myrPython = & "$myrProgram/scripts/Prepare-MyrmeonPython.ps1" -VenvPath $myrVenv -InstallMissing
```

## Personal trading in the desktop

After workspace setup, launch `scripts/Start-Myrmeon-Desktop.ps1` with your chosen ConfigRoot, DataRoot and Python once. The installed `desktop/Myrmeon.exe` uses the saved desktop settings when opened directly. Open Accounts to configure a supported account. Use a dedicated loopback PostgreSQL 16 database for the Journal. Place its connection object in `<ConfigRoot>/pg.json` with host, port, database, user and password. Keep it private. The research storage configuration alone does not configure the Journal. The desktop does not install, create or start PostgreSQL for you; this source version has no trusted product-owned cluster record. Start your configured database yourself, then retry the account action. Do not point it at a fresh empty database to make a connection error disappear.

In **Settings → Trading accounts**, select an account and click **Authorize trading** once. No market, limit or expiration is required. The permission is saved for that account and credential revision. You can revoke it here before first use. The first order or strategy review uses its own market terms to start the account service. The button never submits an order, grants exchange permissions or transfers money. Strategies use their confirmed Grant, Task and funded balance.

### Check readiness without placing an order

| Symptom | What to check |
| --- | --- |
| Private account data is missing | With permission, verify the selected account and its read access. Enter credentials only in the private window. |
| Balances appear but trading is inactive | Check local activation and saved limits for this account. |
| The venue denies access | Check the venue's trading permissions and product eligibility for the selected market. Local activation cannot change them. |
| The Journal is unavailable | Check the configured endpoint, database login and original history using the [Journal guide](docs/postgres-service.md). |
| The desktop works but the Agent is denied | Check the MCP principal, workspace and granted scopes. Research access alone does not permit private reads or trading. |

Settings → Trading accounts and the Live trading account strip show the same current account, venue/product, service state and the one allowed account action. A single account is selected automatically; with several accounts choose the account alias. Old activation receipts are history and do not offer another restore action. The first time an account is used for a personal ticket, confirm activation; it submits no order. The kept draft is then reviewed again against the enabled account, and only its own confirmation submits the order. Later ordinary tickets reuse the saved account limits and real fee ceiling instead of asking you to re-enter them. Use **Live trading → Order**, **Import contract** or **Agent proposals**. Activity reads the selected account's original requests and orders, and supports withdraw before admission or cancel on the exact working order. The desktop owns the review and confirmation. The optional sealed profile is described in [Manual Live](docs/manual-live.md). Existing sealed profiles and active account owners stay in their original locations. Keep the old package for recovery and never start a second writer against the same account.

## Initialize or adopt operator configuration

The setup entry applies to the current shell. Set a fresh private ConfigRoot for this edition and retain the DataRoot that holds your reports, Skills and research memory. `-Initialize` creates missing configuration and data directories and puts new MCP and strategy runtime state under `<ConfigRoot>/runtime`. It registers missing raw and history roots in `storage.json` while preserving existing values. To use established raw or history locations, supply their existing storage settings file with `-StorageConfig` to workspace setup and desktop launch. The setup reads that file without rewriting it. Daily use omits `-Initialize`. Venue credentials use the distinct per-user Windows DPAPI store. [Install alongside an earlier edition](docs/MIGRATION.md)


```powershell
. "$myrProgram/scripts/Use-Myrmeon.ps1" -ConfigRoot $myrConfig -DataRoot $myrData -Principal local-research -Python $myrPython -Initialize
```

After initialization, verify that the desktop bridge, MCP server and CLI use the same `MYRMEON_STORAGE_CONFIG` and `MYRMEON_MCP_*` settings. Check registered roots and volume free space with `get_storage_usage` or in the desktop settings. If the desktop reports `INSTALL_CONFIG_MISSING`, relaunch through `Start-Myrmeon-Desktop.ps1` with the selected paths.

Initialization seeds a missing `skills/INDEX.md` and retained revisions in a new Skills workspace, and creates `research-memory/GENERAL.md`, `markets/` and `strategies/` when absent. Existing or partial Skills workspaces keep their files. Use the same `MYRMEON_DATA_ROOT` for an MCP client launched outside the setup shell. [RSI Workspace](RSI-WORKSPACE.md)

Analysis reports written by the Parent Agent are user data under `<DataRoot>/research-reports/`. The release package ships only the report template at `mcp/templates/research-report.md`; it never contains a user's reports, research memory, journals or credentials. Keep those external directories when upgrading or reinstalling.

After the operator confirms local research, enable it through the workspace setup command. The switch adds only `research` and `data` access for the configured workspace principal, covering market reads and local backtests. It keeps existing grants and approvals and reuses an active grant that covers both scopes. This local research grant persists across restarts until the operator removes it. Paper deployment, private account access, capital and real orders keep their separate permissions. Use a separate operator authorization for those capabilities.

```powershell
. "$myrProgram/scripts/Use-Myrmeon.ps1" -ConfigRoot $myrConfig -DataRoot $myrData -Principal local-research -Python $myrPython -EnableLocalResearch
```

The operator can register history and simulation targets in the external catalog. Configure absolute or catalog-relative paths, archive storage roots and any explicit HTTPS allowlist. [Market data](docs/capabilities/Market-data.md) · [Credentials](docs/credentials.md)

## PostgreSQL for connected Paper and Live

Choose the case that applies to your lane:

- **You only use offline Backtest or MCP discovery.** Continue to the workbench and MCP setup. PostgreSQL is optional for those tasks.
- **You are upgrading an existing lane.** Keep the original database and follow [migration](docs/MIGRATION.md).
- **You have a PostgreSQL 16 server for a new lane.** Reuse the approved server with a newly assigned empty database dedicated to this edition. Select the actual `psql.exe`, host, port and login role. Keep earlier lane databases with the installation that owns them. [Migration](docs/MIGRATION.md)
- **You need a PostgreSQL server for connected lanes.** Use [Requirements](REQUIREMENTS.md) to obtain PostgreSQL 16 and the client tools. Then provision a dedicated database. The native Journal client connects without PostgreSQL TLS. Use loopback or an approved private link with independent transport protection.

### Example for a new database

These commands are for the database administrator creating a new role and database. Substitute the local administrator login, the installed `psql.exe` path and the actual connection details.

```powershell
$myrPsql = (Get-Command psql.exe).Source # or use the actual installed psql.exe path
$myrPgPort = [int](Read-Host 'Port of the approved PostgreSQL server')
& $myrPsql --version
& $myrPsql -X -h 127.0.0.1 -p $myrPgPort -U postgres -d postgres
```

In the private `psql` console, create the application role and database. Type the new password privately when `\password` prompts for it.

```sql
CREATE ROLE myrmeon_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE;
\password myrmeon_app
CREATE DATABASE myrmeon OWNER myrmeon_app TEMPLATE template0;
\q
```

### Connect and check

Use the new database's connection details in a private configuration based on the package's `config/pg.example.json`. The [Paper lane guide](docs/lane-operations.md#offline-paper-sample-and-daily-operations) shows how to pass it to `prepare`. Journal initializes the `myrmeon_journal` schema at startup and needs permission to create the schema and write its tables. Check the Journal readiness reported by `start`.

If you want to check the login before starting the lane, run this with the assigned application role and database:

```powershell
$myrPsql = (Get-Command psql.exe).Source
$myrPgHost = '127.0.0.1'
$myrPgPort = [int](Read-Host 'Assigned PostgreSQL port')
$myrPgUser = 'myrmeon_app'
$myrPgDatabase = 'myrmeon'
& $myrPsql -X -v ON_ERROR_STOP=1 -h $myrPgHost -p $myrPgPort -U $myrPgUser -d $myrPgDatabase -c "SELECT current_database(), current_user;"
```

Administrators who pre-provision database objects can apply the package's idempotent `sql/001-journal.sql` in the assigned database. The server administrator manages storage, access policy and backups.

## Launch the workbench and connect MCP

Start the Tauri workbench with the same Python interpreter and external roots used by MCP. If WebView2 is missing, install or repair the [Microsoft WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/) first.

```powershell
& "$myrProgram/scripts/Start-Myrmeon-Desktop.ps1" -Python $myrPython -ConfigRoot $myrConfig -DataRoot $myrData -Principal local-research
```

A fresh workspace can show empty strategy, account and run lists. In the session where you set the installation paths, run the checks below. The diagnostic requires the desktop executable and a private bridge that replies to ready and hello over stdio. It closes that bridge without opening a window, checks the control executable and discovers MCP tools. Inspect the reported principal. Tool discovery is available before a grant is active.

```powershell
. "$myrProgram/scripts/Use-Myrmeon.ps1" -ConfigRoot $myrConfig -DataRoot $myrData -Principal local-research -Python $myrPython
& $myrPython "$myrProgram/scripts/Test-Myrmeon.py"
```

Configure an MCP client with `command` set to the full Python path and `args` containing the full `src/myrmeon/runtime/mcp_server.py` path. Provide `MYRMEON_MCP_PRINCIPAL`, `MYRMEON_DATA_ROOT` and the matching grant, state, strategy state, audit, control, catalog and approved policy paths explicitly if the host does not inherit the shell environment. Call `get_session_context {}` and verify the resolved installation and permissions. [MCP host example](mcp/README.md#connect-a-client)

## Run research and connected lanes

Use [Operate a Myrmeon lane](docs/lane-operations.md) to run the provided research sample, start the independent Backtest service, or prepare and supervise Paper and Live. The product CLI allocates local ports, writes matching native configuration and runs the normal component readiness checks. A new Paper lane includes the Journal and independent SimVenue evidence paths needed to verify a same-lane restart.

Connected lanes persist outside the UI and MCP client. Run the lane start command in its dedicated terminal. Complete authenticated STOP and settlement before requesting managed shutdown. For daily research, start only the Backtest service and the interfaces in use. Closing the desktop leaves independently running native lanes and background backtests in place.

Install an update into a new sibling directory. Verify exact hashes, stop and reconcile the existing scope, back up external configuration and data, and switch launch paths. Keep the previous version available. The package's `scripts/install_release.ps1` can install an extracted directory or ZIP into versioned folders and report its selection via `-Status`. [Upgrade, rollback and uninstall](docs/MIGRATION.md) · [Troubleshooting](TROUBLESHOOTING.md) · [Capabilities](CAPABILITIES.md)

With the development helper, keep the previously selected program and its installation manifest. Rollback uses that selection when recorded. Extra or modified files may remain after uninstall. Read [the Windows recovery instructions](docs/MIGRATION.md#stop-roll-back-or-uninstall) before changing a prefix.

## Enable the Parent Agent

Initialize the external research workspace with the setup command. Supply the same CPython path via `-Python` if the default launcher differs. `-InstallParentSkill` installs an optional Codex entry that routes to the selected workspace revision. Known stock r1–r6 bootstraps are backed up and refreshed when this option is selected. Other differing copies are preserved. Review older copies for forced inventory calls. See [migration](docs/MIGRATION.md#agent-entry-upgrade). MCP hosts with a research grant can call `read_research_method` for the catalogue and then for the chosen retained revision. See [RSI Workspace](RSI-WORKSPACE.md). New workspaces include Strategy Operations. Hosts without file access can load the common entry using `read_research_method {"source":"program"}`. Existing catalogues retain their adopted methods.
