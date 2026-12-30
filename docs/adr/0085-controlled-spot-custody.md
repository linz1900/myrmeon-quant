# ADR 0085 · Retain controlled Spot evidence before losing the writer

[ADR 0090](0090-controlled-spot-later-allocation.md) adds a controlled post-activation allocation with the same independent custody requirement.

Accepted on 28 December 2026 for private local tests. Extends [ADR 0081](0081-quarantined-spot-archive-replay.md), [ADR 0082](0082-controlled-spot-placement-receipts.md) and [ADR 0083](0083-controlled-spot-capital-history.md).

## Decision

The trusted test parent takes custody while the original process is still alive. A digest inside the replacement configuration cannot establish the origin of an otherwise consistent archive. If both the archive and that configuration change together, an invented native order can have the same client ID, strategy, price and size as an original bid.

The [parent](../../tools/spot_archive_custody.py) writes a fresh file outside the original writer directory, its PostgreSQL data and the replacement lane. It flushes the copy, checks the bytes and retains separate commitments in memory. The retained inputs depend on the writer.

- For the original Service, obtain the epoch-one durable boundary and events in one PostgreSQL statement. Reject unmatched rows. Recompute each payload digest and the ten-field v2 event identity, including for observations outside the capital and ACK sets. Check sequence continuity, database projections, all funding links, installed orders, approved proposals or manual requests and every available placement ACK. Preserve that Journal prefix, the funding/2 bundle and the actual origins. A funded or activated order without a placement ACK contributes no origin.
- For the legacy Gateway fixture, preserve the funding/1 opening, six placement origins and their scheduling timestamp against the running writer's marker. This fixture does not supply the original Service Journal.

When checking the original Service after shutdown, compare the captured events to the same range in the original Journal. Record the count and kinds of excluded later events. Fail the test if the final capture missed a later capital installation, order installation, acknowledgement, fill or terminal event. The observer cannot promote a later event into the retained prefix.

Seal the version-specific predecessor, funding digest and sorted unique receipt digests together before stopping the writer. Sort by digest because the order of discovery differs from the order of placement. Independently bind the exact synthetic observation schedule after the loss. Check the account, complete open view, two configured symbols, both history indexes, origin cursor, statement end and wallet time against the peer script. This second commitment cannot replace the first.

## Import and replay

The launcher supplies both commitments and the predecessor through `MYRMEON_RV1_CUSTODY`. No original credential or order directory is needed by the observer. The [controlled archive loader](../../native/myrmeon-runtime/src/recovery/spot_archive.rs) first applies the existing funding and origin checks, then [compares the separate proof](../../native/myrmeon-runtime/src/recovery/spot_archive/custody.rs) on every boot. Missing, truncated, mismatched or version-incompatible evidence stops the import before native reads, epoch advancement or economic changes. With a valid archive, an independently observed order without an original ACK remains external. The Service remains stopped, including on exhausted replay.

The additional requirement applies only to the dual-feature controlled archive importer. A previous launcher without the independent proof must stop. The funding/1 and funding/2 readers, Journal event formats, approvals and ledger effects are unchanged. Never manufacture a missing predecessor from an old replacement directory.

## Limits

This assumes a trusted parent and isolated synthetic processes on one host. The parent and child run under the same operating system user. An environment variable is a launch channel, with no protection against a compromised launcher. The parent keeps its commitments only for this test lifetime. A crash of that process requires fresh independent evidence. File flushes do not qualify physical power loss. Later fills and fees are scheduled observations. There is no attestation of production history completeness, independent organizational custody or authority to trade. Post-activation funding changes and revocations still need separate historical proofs.

[Controlled procedure](../../TESTING.md#historical-spot-ownership-after-order-loss) · [Wave 1 evidence](../../../plans/2.5.0/evidence/engine/origin.md)
