# ADR 0155 · Consume a witnessed refusal in an exited PAPER installation

29 December 2026 · Accepted for one controlled test profile · Extends [0139](0139-pending-receipt-identity.md) and [0141](0141-stopped-refusal-observation.md).

## Problem

A stopped observation proves that the pending key and a local frame agree. Alone they cannot prove which original proposal the Service refused. A separate [checkpoint copy](../../../plans/2.5.0/evidence/engine/stopped-copy.md) shows that a transition can be encoded, but has no claim on the installed Worker. Restarting a strategy for receipt collection could submit another order.

## Decision

Use a distinct [test-only receiver](../../native/myrmeon-runtime/src/worker/postsync_managed.rs) with no Service connection, trading lease, callback or market evaluation. The [surviving fixture parent](../../tools/paper_detached_receipt.py) owns a unique temporary PAPER lane, the original observation before socket delivery, the SQL witness and all process handles. It verifies the original Service and Worker exited. Require a subsequent fully reconciled stopped observation, then wait for every component of that replacement to exit before allowing the receiver to start.

The receiver derives the target from its own fixture executable location and the original validation digest. The parent supplies independent pins for the capture, stopped observation and actual prior bytes. The receiver checks the exact registration, attempted generation, stopped owner, managed suffix and clock-independent receipt identity under the fixture lock. It reuses [receipt matching](../../native/myrmeon-runtime/src/worker/postsync_consume.rs), the checkpoint encoder and durable replacement. Check the bound inputs and prior bytes again before committing. A retry accepts only the identical expected result. Preserve the prior economic state, last accepted decision, dirty shutdown marker, approval uses and old pause. An unclean image cannot become a new pause.

## Limits

The normal stopped observer remains read-only. The new receiver exists only under Rust test compilation with the PAPER fee fixture. No path, digest or command is added to a user-facing binary. The lock excludes a competing receiver. Exclusive custody of the underlying lane comes from the parent controlling every process. It cannot protect against other software outside that arrangement. An interrupted host, loss of the parent, a different callback policy or an executable handoff would require separate evidence and an explicit design review. No extension of ordinary trading authority follows.

[Measured process and interruption checks](../../../plans/2.5.0/evidence/engine/detached-refusal.md)
