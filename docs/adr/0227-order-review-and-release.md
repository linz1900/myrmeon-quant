# ADR 0227 · Recheck affected orders and verify evidence before releasing money

Accepted for development on 2026-12-31. Refines the economic mutation rule in [ADR 0226](0226-placement-revalidation.md).

## Problem

A request could be recorded and withdrawn without acquiring any money or inventory. Accessing the mutable ledger still invalidated a different order waiting for its first byte. Conversely, a claim that an order was never sent could reach the release path without matching its approved attempt.

## Decision

Route local request changes, Worker admissions and known writer observations through the same service review. Keep the historical Spot protocol tied to its exact history. Local receipt progress alone does not retire the first-write permission of another order. Recheck the original reservation, liabilities, identity and required coverage when the order set changes. A conflicting decision affects its owner when the owner can be established.

The Service remains the single writer of local reservations. Check dependencies outside the existing writer gate and retire affected first-write reviews under that gate. A write that wins this race precedes publication of the new reservation. The new order must wait for durable approval before dispatch. The original grant, Worker lease and current resources remain necessary. A retired review cannot be revived by restoring the previous value. Once the first byte has left, subsequent observations cannot establish zero delivery.

Keep a shared fence for unbounded changes and loss of integrity. Examples include broken Journal continuity, unapplied venue reports, unknown transport effects and a lost grant. Preserve explicit STOP and the more restrictive historical Spot evidence requirements. Never infer a new grant during replay.

Validate non-delivery against the installed order, original authorization generation, first placement attempt, writer evidence and prior transport and fill state before a release. Replay must also match the journal envelope. Only the Core can create its reserved local disposition. A duplicate of an accepted fact is idempotent. Reject inconsistent evidence without returning money to available funds.

## Consequences

Review cost is limited to live reviews at the writer. This change adds no global lock or additional approval. The desktop reads the original budget and the cause of a proven refusal from committed evidence. A fee bound remains a reserve. Display fields cannot create a permission or change the ledger.

See [verification procedures](../../TESTING.md).
