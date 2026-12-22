# ADR-0014 · On-demand historical performance

Accepted in candidate source on 2026-12-21. No installed or public version change.

The control handler shares the service loop with trading. Computing historical P&L per book on every status request made UI refresh cost grow with accumulated orders and fills.

In `native/myrmeon-runtime/src/service.rs`, ordinary `STATUS` omits `strategy_performance`. Clients needing the detailed report can request `--action status --performance historical` on a restored native service. The observatory offers an explicit button. The desktop aggregates existing ledger figures from its selected account. No extra writer, lock, background report or cached ledger is introduced.

The detailed report still consumes service time. Revisit a separate read model if frequent detailed requests become necessary. Service status, recovery, reservations and authorization remain authoritative on the original paths. See the [measurement](../../TESTING.md) and `v06_history_curve`.
