# ADR-0232 · Bounded Backtest diagnostics

Adopted for development on 2027-01-01.

## Problem

A caller investigating a stalled Backtest needs to distinguish waiting, a durable claim, a process launch and a terminal outcome. A detail lookup can trigger reconciliation. Raw standard error can contain private paths or strategy text. Neither a process exit nor a log record proves that a report is complete.

## Decision

Keep an optional `diagnostics` field in the existing Backtest task. `DurableLedger._write_task_locked` records observed transitions in the same write as the authoritative state. There is no independent event log, schema migration, background reader or new process owner. Old records can remain snapshots. The first later transition starts a partial history.

The supervised Replay launch opts into `MYRMEON_REPLAY_DIAGNOSTICS=1`. Configured Replay emits a compact `myrmeon-replay-diagnostic/1` start and finish on stderr in place of free-form failure messages. Ordinary invocations retain their previous behavior. An early exit can lose the final event. On the missing-report failure path only, the owner accepts a recognized finish code consistent with its observed exit from the first 1,200 log bytes. An older runner or a missing hint leaves the task reason intact. An exit code, report proof and existing cancellation rules continue to determine the outcome.

`read_backtest_diagnostics` uses the existing research permission and exact principal and Backtest identity. It projects the stored task without recovery, report access, child management or a caller-selected path. It exposes up to five observed transitions and three allowlisted Python launch locations. It does not capture locals, raw stack text or a Rust call stack.

## Trade-offs and verification

Reading arbitrary files would widen disclosure. Polling detail can change an active task. A separate append stream would need its own retention and recovery rules. The selected design gives up detailed exception text and cannot recreate missing history. Revisit if tasks gain multiple execution attempts, a larger vocabulary or per-attempt ownership. Use a new schema for incompatible semantics.

See [the read contract](../../mcp/README.md#backtest-diagnostics), [tests](../../mcp/tests/test_backtest_diagnostics.py) and [development validation](../../VALIDATION-BACKTEST-DIAGNOSTICS.md).
