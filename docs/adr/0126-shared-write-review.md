# ADR 0126 · Review the first shared write

Accepted on 28 December 2026 for managed shared PAPER. Extends [ADR 0088](0088-shared-paper-first-placement.md) and applies to the controlled [first fee comparison](0114-managed-paper-first-fee.md).

## Problem

The first strategy decision following a clean pause can be a hold. A later placement has a different input, account revision and receipt boundary. A Worker can also process the hold and the next book before publishing a new checkpoint. Comparing only the activation file misses later changes. Requiring a fresh file for every decision conflicts with coalesced checkpoint writes.

The Service checks the paused source and sibling STOPs at admission. A file can change after queueing or between nonblocking attempts that wrote no bytes.

## Decision

Retain the verified Service watermark and its ordered input history. Read the resumed candidate from the managed registry. Require its generation and input position to respect the verified floor. A file at that generation must have the verified seal. Compare the session, scope, program and authorization to the opening proof. Derive the accepted receipt identity at the file boundary and the final accepted cursor from the retained suffix. Match accepted receipts to the original Core decisions. An older pending hold must correspond to its later receipt. A pending sale must carry the submitted payload. Keep the normal Worker save policy and the separate test-only callback check.

At release, derive paths from the original installation and each stopped sibling. Require their existing seals and the exact owner set. Store the proof digests and expected checkpoint sizes and digests in the in-memory Gateway review. At the first transport callback and every retry before any positive byte, compare those files, the three reviews and global STOP outside the writer lock. Under the lock, preserve all ordinary STOP, generation, lease, deadline and authorization checks. A failed review closes the scope. A later file repair cannot restore authority.

[ADR 0128](0128-shared-zero-prefix.md) retains this review when the opening decision itself attempts placement and no positive byte is written.

## Limits

The mutable candidate is checked at admission. Only the immutable original and sibling files enter the transport snapshot. Sampling independent files cannot serialize an edit with a syscall. Keep emergency STOP independent of these reads. Do not infer a cancellation from an interrupted send after a positive byte. No new grant, automatic takeover, live route or persisted schema follows from these checks.

[Tests](../../TESTING.md#shared-write-review) · [Evidence](../../../plans/2.5.0/evidence/engine/write-review.md)
