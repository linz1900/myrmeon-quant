# Development log

## Choosing a research agent

Documented both MCP client options in the English and Chinese introductions. Verified the installation section and the companion links.

## 2027-01-02 · Installed research report verification

The local Windows installation now serves verified research report pages through the selected MCP slot. The installed client discovered 81 tools, listed six matching records on the requested page and reassembled a 4,508-character report in two reads with a matching SHA-256. Clean package smoke passed 8/8. No inference or trading was used for this installation check. This source update does not publish a binary release. See [report access](docs/adr/0236-verified-research-pages.md).

## 2027-01-01 · Backtest diagnostics

Integrated task lifecycle recording, a scoped research read and opt-in native Replay codes. Preserved existing report identity and cancellation semantics. Replaced a stale tool count test with schema coverage and uniqueness checks. The rolling window test now drives the nanosecond clock and simulates the requested capture duration. See [development checks](VALIDATION-BACKTEST-DIAGNOSTICS.md).

## Myrmeon Colony documentation

Both README editions now use the Myrmeon Colony name and link to the renamed repository. The previous links used the former repository slug. No Quant runtime changes.
Checked both language links against the public GitHub repository name after the rename.
