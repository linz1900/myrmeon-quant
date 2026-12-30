# ADR 0023 · Recover a backtest by its original command

26 December 2026 · Accepted for desktop development. Packaged execution remains unverified.

## Problem

An IPC timeout can occur after MCP accepts a backtest. If the renderer does not yet have the command ID, a second submission can create a duplicate task. A cap on the first files visited also hides older unresolved commands among completed receipts. Editing inputs during file registration or composition can leave a stale result on screen.

## Decision

Use the existing [desktop outbox](../../desktop/bridge/workbench_bridge.py) and MCP ledger. Give the renderer an ID before dispatch. Bind it to the canonical submission digest. Treat each changed file, registration, provenance, format or binding as a new input revision. Discard a reply for an obsolete revision and recheck the revision after reserving the ID.

1. Write RESERVED first. Only a matching claim can change it to PENDING. Hold the cross-process lock for a local receipt transition and release it before invoking MCP.
2. Permit one dispatch under the original command. Repeating the call reads its state. A lookup that closes an unused reservation as UNSENT prevents a delayed claim.
3. Preserve PENDING or UNKNOWN across uncertainty. Recover the task using a matching submission receipt or verified full task. Require explicit command-bound evidence of rejection before task creation. Keep a confirmed acceptance when a late timeout arrives.
4. Page unresolved receipts by exclusive command ID. Completed receipts consume no page slots. Report unreadable records. A cursor identifies a position in a changing directory and does not freeze a snapshot.

The [outbox regressions](../../desktop/bridge/tests/test_outbox.py) and [lost-reply integration](../../desktop/tests/verify_snapshot_receipt.py) exercise this decision. One-point replay preserves a pinned observation window. It establishes no return over an interval.

## Consequences and limits

Deploy the renderer, Tauri host and bridge together. The private submit operation requires a reserved command. Existing PENDING and UNKNOWN records remain readable. A lost reservation reply can strand an inert file. No automatic resubmission or time-based reuse is safe. Explicit cleanup of old reservations is outside this decision. A command without enough evidence can remain unresolved. A page may require inspecting many files. Verify process timeout, restart and packaged stdio separately before release.

This protocol governs research tasks only. Trading submission, client identifiers and economic STOP remain under [ADR 0022](0022-session-evidence.md).
