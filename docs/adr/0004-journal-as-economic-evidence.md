# ADR 0004 — Use the durable Journal prefix as evidence of economic events

**English** · [简体中文](0004-journal-as-economic-evidence_CN.md)

**Status** Accepted (retrospective). The independent Journal was in place by `3df12d8`. Commit `5be9fd3` added history checks for recovery owner replacement.

## Context

The Trading Service and Journal can restart independently. A database commit can succeed even if its acknowledgement never arrives. Neither an in-memory balance nor the last sequence number received tells recovery which events are durable.

## Decision

In Paper and Live, the [independent Journal](../../native/myrmeon-runtime/src/journal.rs) writes economic events to PostgreSQL. Each stream keeps absolute sequence numbers across runtime epochs. Recovery uses the contiguous prefix verified in PostgreSQL (D). The next epoch continues at D + 1. The Journal can buffer events beyond a gap, but D cannot advance past it.

The producer tracks events produced (P), received (R) and durably stored (D). It releases copies through D only after validating the acknowledgement against the stream, epoch, session, contiguous sequence and digest. If the commit outcome is uncertain, the Journal reads back the stored events. Identical retries are idempotent. Conflicting content is rejected.

## Alternatives and trade-offs

Releasing copies at R risks losing events before commit. A synchronous write-ahead log on the producer would add disk latency to the trading path. Keeping copies in bounded memory means Journal lag consumes buffer capacity. After a producer crash, recovery of the entire unacknowledged tail is not guaranteed.

## Scope

D establishes local durability. Venue acceptance and fills still require reconciliation. Preserve the original economic records when changing configuration, as described in the [account upgrade guide](../live-account-upgrades.md). Historical grants confer no authority over another wallet.

## Verification and review

Run the [batch acknowledgement and recovery tests](../../native/myrmeon-runtime/tests/journal_batch_ack.rs) against a disposable PostgreSQL instance. Check that a lost acknowledgement produces no duplicate rows, D never regresses across restarts, and gaps or digest conflicts prevent further advancement. The tests skip when `MYRMEON_TEST_PG_PORT` is unset.

Revisit sequence ownership, commit verification and retention if a stream gains multiple writers, the storage backend changes, or every unacknowledged event must survive a producer crash.
