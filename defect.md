# Defects and open work

## 2027-01-01 · Missing active Backtest evidence

A task could lack safe evidence of the last observed stage. Looking up task details could also reconcile results. Fixed in development with a non-reconciling principal-bound read. Tests cover cancellation races, repeated queries, interrupted ownership, legacy snapshots and error filtering. Old tasks lack retrospective events. A terminated child may leave no finish code. See [validation and pending work](VALIDATION-BACKTEST-DIAGNOSTICS.md).

Two stale regression fixtures also failed independently of the feature. They assumed a fixed 66-entry registry and a seconds-only clock. Updated the fixtures to check the registered schemas and actual window deadlines. No market capture behavior changed.
