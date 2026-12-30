# ADR 0048 · Preserve an unassigned Spot order before the first durable event

Accepted for controlled development on 27 December 2026. Extends [ADR 0046](0046-spot-recovery-quarantine.md) and [ADR 0047](0047-mixed-spot-quarantine.md). Earlier records keep their original meanings.

## Problem

A Service can submit its first order after the Journal has registered the writer but before any event is durable. Startup used to reject the missing opening event. The venue order could therefore remain unobserved. An empty result alone cannot distinguish a fresh account from a partial copy, an uncommitted append or a different writer.

## Decision

Allow a single restricted observation only for a static strategy on the authenticated, leased, loopback Spot fixture with both controlled features. Require the original epoch record, boot, stream, writer and approved configuration digest. The separately synced controlled epoch record binds the complete lease owner, including process ID and start time. Check that the rolling witness is absent in an accessible Journal state directory. Missing lease metadata from older builds is insufficient. Reject rolling and checkpoint sources, pinned or present witness files and existing tapes. Preserve ordinary startup and production send gates.

The [serving Journal](../../native/myrmeon-runtime/src/journal.rs) takes the same PostgreSQL transaction lock used for append and reads a fresh snapshot after waiting. Require a positive, matching last writer epoch, only zero watermarks and zero digests, no events and no opening schema. The [recovery connection](../../native/myrmeon-runtime/src/recovery/empty_spot.rs) checks the whole stream separately before and after the signed read. A connection to a different empty stream cannot substitute for the lease and the serving Journal.

Require a clean opening without local activity, a consistent priced wallet and a complete supported open set with an unexplained order. [Core](../../native/myrmeon-core/src/spot_inventory.rs) binds the opening digest, previous writer epoch and explicit zero boundary to sequence one of the new epoch in `myrmeon-spot-unranged-inventory/3`. Record an unresolved account obligation. Never synthesize a local decision, installation, order ID, range, grant or spendable amount. Missing rows on later scans cannot release it.

[PostgreSQL replay](../../native/myrmeon-runtime/src/recovery.rs) rechecks the prior zero boundary including stray events before delivering sequence one. Full economic replay validates the opening. A later standalone image can retain the link but cannot independently recover a superseded opening. Keep older readers away from these records.

## Consequences

This is a blocked reconciliation. The first observation can itself be lost before durability. Neither this decision nor the previous ones establish execution history, a right to resubmit, cross-account isolation or a safe independent first write. A second crash during quarantine, unsupported rows, an absent prior watermark and incomplete evidence require separate treatment. See [controlled observations](../../../plans/2.5.0/evidence/phase2/cancel-tail.md#first-event-spot-quarantine) and [negative checks](../../native/myrmeon-runtime/src/recovery/empty_spot_tests.rs).
