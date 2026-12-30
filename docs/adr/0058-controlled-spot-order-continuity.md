# ADR 0058 · Retain contradictory Spot order evidence across controlled owners

[ADR 0069](0069-controlled-spot-terminal-facts.md) extends the original terminal ID check with order and trade digests and specifies the version 1 migration boundary.

Accepted for controlled development on 27 December 2026. Extends [ADR 0056](0056-observed-orders-and-managed-capture.md) and preserves the permission boundary in [ADR 0054](0054-history-consistency-and-pause-origin.md).

## Decision

An anonymous bid can be replaced by another bid with identical terms without changing wallet totals. A fresh owner needs to know about the earlier identity even when no economic event changed. A Journal sequence by itself cannot distinguish two such observations.

Use one [bounded record](../../native/myrmeon-runtime/src/service/known_orders_store.rs) for both controlled history readers. Include the account origin, account, venue, domain, timeline, logical run and granted instruments in a scope digest. Bind the saved observations to the account UID, credential revision, observation time, Service epoch and Journal position. Preserve each open order's symbol, native ID, side, price, quantity, execution, first observed update and optional creation time. [Retain terminal IDs](../../native/myrmeon-runtime/src/service/known_orders.rs) from reconciled history so a later open list cannot reintroduce them. There is no ownership reassignment.

Keep the snapshot beside the status file with extension `spot-orders.json`. Record its digest separately beside the STOP file with extension `spot-orders-head`. Neither path replaces the STOP record. The Runtime also remembers the last verified digest across capital owner replacement. A missing pair is eligible for initialization only in epoch one before a successful publication. Reject an incomplete pair, a digest or schema mismatch, extra fields, a changed scope, regressing facts, a future epoch, a future Journal sequence or a different digest at the same sequence. Retain the one MiB snapshot bound and reject overflow without dropping terminal IDs.

Invalidate any previous exception before the exchange read. After the response checks, load the prior record, reconcile the candidate and write and verify the snapshot followed by its separate commitment. Publish the new in-memory digest only after both writes succeed. A failed update leaves independent admission closed. Interruption between the two writes can leave an inconsistent pair. Do not rebuild it from a fresh open-order list. Keep the independent path blocked until trusted evidence is available.

## Limits

These are controlled fixture files under the Service's existing single-writer assumption. The digest detects corruption and a one-file rollback. A coordinated rollback of both files after process loss, migration of both roots, independent proof of earlier Journal ancestry and undetected concurrent venue activity remain outside this guarantee. The record confers no permission, proves no history completeness and restores no lease. This conservative policy can deny controlled recovery when the first observed epoch has no prior record.

[ADR 0059](0059-controlled-spot-history-at-restart.md) extends the check to selected controlled Service restarts. Only controlled acquisitions with both fixture features use this storage. No disk I/O is added to ordinary trading, Core replay or the final writer check. An ordinary array scan remains diagnostic. The counted peer still requires the existing current checks before instrument C can write.

[Procedure](../../TESTING.md#controlled-spot-order-continuity) · [Evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md#controlled-spot-order-continuity)
