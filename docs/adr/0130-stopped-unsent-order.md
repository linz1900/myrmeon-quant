# ADR 0130 · Stopped recovery for an unsent order

28 December 2026 · Accepted for the controlled shared PAPER fee fixture · Extends [ADR 0128](0128-shared-zero-prefix.md)

## Problem

The Journal can persist a transport outcome and reservation release before the Service receives its acknowledgement. The venue cannot supply a terminal for an order that never left the writer. Requiring one during fee validation blocked even stopped recovery. Absence on a venue tape or a final OMS state alone cannot prove what the writer did.

## Decision

Only in the test owner with `paper-fee-fixtures`, after replay of the full durable history, [verify a single direct sale](../../native/myrmeon-runtime/src/recovery/paper_first_adapter.rs). Join its accepted receipt, installation, exact zero-byte transport fact and full release by identity, sequence, owner, generation, attempt and revision. Reject extra order events, writer progress, venue identity, fills, fees or a remaining observation obligation.

The temporary post-fee image must still satisfy the original terminal comparison for every other accepted order. Reconcile the complete trade tape and charge history. Report the single unsent ID separately. Preserve the public terminal count and the negative local coverage diagnostic. Do not synthesize an exchange acknowledgement, a clean Worker pause or a send grant. The [ordinary recovery path](../../native/myrmeon-runtime/src/recovery.rs) retains the strict all-order check.

## Limits

This deliberately refuses uncertain writes and additional unsent orders. Reconsider only with durable evidence for the additional writer shapes and independent crash tests. The [interruption and surviving-owner control](../../../plans/2.5.0/evidence/engine/ack-proof.md) have different authority and different outcomes. The interrupted owner cannot continue trading.
