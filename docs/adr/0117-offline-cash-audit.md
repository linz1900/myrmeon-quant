# ADR 0117 · Read a witnessed cash prefix after the observer exits

Accepted on 28 December 2026 for private local diagnostics. Extends [ADR 0116](0116-local-cash-stream.md).

## Problem

A settled stream cursor cannot represent a durable order with part of its response still outstanding. The [committed reader](../../native/myrmeon-runtime/src/local_depth/simulation/committed.rs) can distinguish these states, but its earlier process comparison required a surviving observer and a running disposable database. A caller inspecting a historical cut must not mistake a predicted cancellation for a posted release.

## Decision

Expose [one read-only entry](../../native/myrmeon-runtime/src/local_depth/simulation/committed/inspect.rs) over canonical stdin for an ordinary private version 3 request. Require the independent original binding as an argument. Compare the request frontier, ordered original placements, exact response and observed history, epoch 1, durable head and Journal with the existing replay and risk checks. Reject an ambiguous field or normalized order or report. Preserve the original batch and stream contracts.

Return either a settled projection digest or only the names of the pending receipt effects. Neither output can be submitted as a receipt batch or a continuation. A successful diagnostic has no authority over the writer or its holds. Keep database and filesystem access in the optional controlled exporter. In particular the reader must never derive a trusted binding from its own input.

## Consequences

A retained cut is inspectable after a clean capture and shutdown. Its binding does not establish recency, source authenticity or completeness beyond that cut. The caller needs independent custody of the original evidence. If it is lost, remain stopped. Removing the command leaves all existing Journal, checkpoint and input readers intact. No production writer, migration, live mode, permission change or automatic recovery follows from this decision.

[Operator contract](../../LOCAL-CASH.md#audit-a-retained-cash-cut) · [Offline results](../../../plans/2.5.0/evidence/engine/offline-cash.md)
