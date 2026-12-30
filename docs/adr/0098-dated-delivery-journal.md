# ADR 0098 · Rebuild covered deliveries at exact input boundaries

28 December 2026 · Accepted for private synthetic testing. Extends the [covered matcher](0095-covered-arrival-and-depth.md) and the custody requirements in [ADR 0097](0097-local-committed-reconstruction.md).

## Problem

Admission can hold cash before arrival. Arrival can fill only part of an order and convert its hold to a dated payable. A later clock can post multiple pairs of legs. A trade list omits queue priority, the admission fee schedule, cancellation and consumed depth. Final balances alone cannot distinguish these histories. The existing debt field must keep its original meaning.

## Decision

Use one [bounded transition](../../native/myrmeon-core/src/delivery/matching/journal.rs) per visible input in a dedicated simulation history. Bind the canonical experiment and the current visible prefix separately. The full input digest is an archive identifier. Matching and the decision never consult a future observation. Each transition identifies its predecessor, clock, order changes, new fills, ordered commitments and posts, and the digest of the complete reporting projection. A commitment includes both asset amounts, fee, owner and value time. A post consumes that commitment by ID. One input can do both in order. The financial revision advances once for a ledger change or delivery effects. Repeated observations can advance the input count alone.

Recompute the prefix with the [same private matcher](../../native/myrmeon-core/src/delivery/matching.rs). Check the independent input pin, length and complete ordered archive pin, then compare every event field including fields outside the legacy event ID. Expose only the verified report from inspection. A separate simulation request names a later end and revalidates the original prefix before staging a suffix. Neither function persists anything. The test importer copies only authenticated original rows. Never synthesize absent history from a plausible match or open a second spendable balance store.

## Isolation and trade-offs

The default event reader rejects the opt-in tag. Ordinary economic replay and identity backfill refuse it even in a feature-unified build. The Runtime append protocol admits the experimental tag only in the doubly gated library test for the dedicated stream. [The driver](../../native/myrmeon-runtime/src/local_depth/dated_pg.rs) uses temporary loopback databases. No product writer, migration, permission, network adapter or database schema change is enabled. Existing production histories and their readers keep their existing shapes.

Reconstructing all reporting boundaries adds work as history grows. Limit this evidence format to 128 inputs and one MiB of canonical input. It has one synthetic epoch, an immutable contract and one simulated posting owner. The [witness](../../../plans/2.5.0/harness/dated_pg.py) must survive writer loss. Its in-memory fixture is unsuitable for production custody. The scripted matcher does not produce an independent broker statement. Revisit before a product format change, a live data source, a writer epoch transition or an actual Worker handoff. Require atomic migration, reader and rollback evidence separately.

## Verification

[Private replacement evidence](../../../plans/2.5.0/evidence/engine/dated.md) and [targeted checks](../../TESTING.md#rebuild-pending-covered-deliveries) describe the exact boundaries and remaining gates.

[ADR 0099](0099-covered-epoch-reconciliation.md) adds a separate statement-bound reader for successive generations. The original single-epoch interfaces and their replacement tests remain in force.
