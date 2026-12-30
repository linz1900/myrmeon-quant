# ADR 0088 · Retain the first placement review after a shared PAPER no-order decision

Accepted on 28 December 2026 for the existing local shared PAPER profile.

## Problem

A genuine paused session may reopen with a valid decision that places no order. Its receipt advances the Worker and economic state. Checking only that first proposal leaves an interval in which either original approval can disappear before a later placement. Requiring the old first book again would bind the next decision to an obsolete input.

## Decision

The [Service](../../native/myrmeon-runtime/src/paper_resume.rs) separates the opening decision from the first placement review. On a shared no-order acceptance retain the original owner, reviewed scope and pause evidence. Check the deployment and both resume records against their retained content and use bindings at the next placement. Revalidate the STOP records, source checkpoint, current target book and reader, account revision, registry, generation, lease, sibling and open obligations. Normal order validity and risk checks still follow. No-order receipts cannot consume this review. A different owner cannot inherit an earlier approval by matching a strategy name.

The [Gateway](../../native/myrmeon-runtime/src/gateway.rs) carries an independent pending review for the first shared placement. At the local transport callback, [check the approval file](../../native/myrmeon-runtime/src/gateway_paper_review.rs) for the three original, unique, unexpired records and sample the STOP file. Never do filesystem work inside the lock used by STOP. Under that lock recheck the normal in-memory gates and attempt the nonblocking write. A would-block retry must still pass review. Only a positive byte count retires the writer review. The Service observes that result separately from Core admission.

A failed file review latches the scope closed and invalidates the strategy lease. A proven-unsent fact or subsequent proposal lets the Service retire the owner. Putting the original file back cannot reset the latch. The existing treatment of ambiguous transport after a write is unchanged. Cancellation does not consume the placement review.

[ADR 0126](0126-shared-write-review.md) adds the stopped installations to the transport review and specifies the receipt check across coalesced Worker saves.

## Limits

The file check observes the snapshot available before taking the lock. It does not serialize an independent file edit with the syscall. The synchronized STOP and generation checks retain their own ordering. Do not treat saving a file as acknowledgement from the writer. No new live authorization path, resumed receipt consumer or automatic restart is introduced. [ADR 0086](0086-stopped-paper-receipt-evidence.md) still applies to an interrupted owner without a genuine pause.

[Worker evidence](../../../plans/2.5.0/evidence/engine/worker.md) · [Test procedure](../../TESTING.md#shared-paper-first-placement-after-no-order)
