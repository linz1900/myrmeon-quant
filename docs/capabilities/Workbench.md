# Local Tauri workbench

## Market data workspace

**Markets**, **Data sources**, **Captures** and **Imports** share the instrument context. The first view explains capabilities, the second manages public observations and recording, and the last two identify retained data. Return to Markets from a record to check its exact coverage. A support label can appear beside a next action such as selecting an instrument.

**Settings → Accounts** presents the exchange read, the local Service and order history separately. A current balance cannot confirm that an earlier order was filled. A recorded STOP result includes its observation time. Query the current Service before relying on it. See [troubleshooting](../../TROUBLESHOOTING.md).

Run `scripts/Start-Myrmeon-Desktop.ps1 -Python FULL_PATH -ConfigRoot CONFIG -DataRoot DATA` with the Python 3.12 environment used by MCP. The desktop uses Windows WebView2 and a private stdio bridge. [Install](../../INSTALL.md) · [Capabilities](../../CAPABILITIES.md)

| Area | What you can inspect |
| --- | --- |
| Market data | Native Reader captures and registered history. Select an available source to inspect its market, timing, coverage and recorded events. |
| Strategy center | Strategy versions, backtests and analysis reports, Paper runs, and Live read-only records when their sources are available. Backtest submission uses the existing task service under the active research and data permissions. |
| Settings | Language and appearance, local account observations, storage and system diagnostics. Credentials use the separate native entry. |

The program uses the existing external catalog, state directory and principal. Existing research records and linked Paper and Live history remain associated with their saved identities. A fresh workspace can display empty results. For missing history, inspect the reported scope, source and availability. Background backtests and native lanes run independently of the desktop window. [Modes and operations](Modes-and-operations.md)
