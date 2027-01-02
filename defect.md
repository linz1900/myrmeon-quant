# Defects and open work

## Choosing a research agent

The quick start mentioned a coding agent without explaining how the dedicated research agent fits. Both introductions now describe the two options together. No changes to permissions or execution.

## 2027-01-02 · Installed research report verification

The previous experiment read verified the report reference without returning the narrative. The paged Markdown read checks registered ownership and integrity. A local two-page check confirmed the full digest. Optional ledger and event views still require compatible evidence. This check establishes neither experiment ranking nor profitability attribution. See [report access](docs/adr/0236-verified-research-pages.md).

## 2027-01-01 · Missing active Backtest evidence

A task could lack safe evidence of the last observed stage. Looking up task details could also reconcile results. Fixed in development with a non-reconciling principal-bound read. Tests cover cancellation races, repeated queries, interrupted ownership, legacy snapshots and error filtering. Old tasks lack retrospective events. A terminated child may leave no finish code. See [validation and pending work](VALIDATION-BACKTEST-DIAGNOSTICS.md).

Two stale regression fixtures also failed independently of the feature. They assumed a fixed 66-entry registry and a seconds-only clock. Updated the fixtures to check the registered schemas and actual window deadlines. No market capture behavior changed.

## Myrmeon Colony documentation

Both README editions now use the Myrmeon Colony name and link to the renamed repository. The previous links used the former repository slug. No Quant runtime changes.
Checked both language links against the public GitHub repository name after the rename.
