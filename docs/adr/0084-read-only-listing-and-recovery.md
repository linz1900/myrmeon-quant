# ADR 0084 · Compare historical identity before opening a new writer

Accepted on 28 December 2026 for the private read-only boundary in Revision 4.

## Problem

The original order and fill keys include a venue and instrument. A current native symbol can refer to a different listing, a changed fee schedule can apply to a new order, and two configured routes can spend the same wallet. Inferring historical identity from a new alias would change either duplicate detection or the balance available to spend. A matching ending balance also says nothing about a consumed command or a lost Worker response.

## Decision

Keep the original configuration, event and image readers. Verify an independent input pin before interpreting a copy. Reject unknown or lossy forms, invalid settlement assets, inconsistent lane routing, misplaced decision origins and events on another timeline. Legacy orders retain their historical names, fee treatment and client identities. The new readers do not convert an old identifier to a current listing.

For the [local listing reader](../../native/myrmeon-core/src/listing.rs), resolve a native code within its venue and product at the event time. Require that the definition was available by the observation cutoff. Revisions of the same listing must agree on the assets and have consecutive effective intervals. A later reassignment of the native code to a different listing has a different identity. An order retains the terms selected at its original boundary. The new read-only profile understands immediate cash Spot and quote basis points only. Both external modes refuse.

Use a separately pinned [custody map](../../native/myrmeon-core/src/listing/custody.rs) for the inspection. Mode, custodian and authenticated wallet identify the pool. Aliases and products can refer to the same owner. Each pool must have one economic writer and a writer must have one pool. A proposed fill key combines the pool, stable scoped listing and native trade ID. Its equality excludes the specification revision. The audit can flag existing incompatible lanes without mutating them. It does not enforce a process lease. Keep the original MultiDomain state schema, execution keys and Journal format unchanged.

[Migration comparison](../../native/myrmeon-core/src/migration.rs) replays the opening and verifies the snapshot at its actual prefix before comparing the suffix, final semantic digest and both recovery representations. On interruption an original copy is eligible for reading only when nonpublication is proved and frontiers agree. An exact published report selects the compared copy. Unknown publication, a new checkpoint or changed economic, Worker, command, authority or external-delivery evidence requires forward repair. A copy comparison confers no permission to write.

## Consequences and alternatives

This adds a startup comparison and leaves the existing writer unchanged. We rejected rewriting historical Journal rows, deriving native identity from a fee revision, and creating another ledger to host aliases. Those approaches can suppress an unrelated fill or duplicate an obligation. The startup reader requires complete, independently supplied pins. A cold reader cannot invent a missing predecessor. The experiment supplies synthetic producer and STOP evidence. A future cutover must demonstrate actual producer fencing, durable publication, compatible readers and recovery under one writer before enabling new durable formats.

[Identity checks](../../native/myrmeon-core/tests/listing.rs) · [Copy rehearsal](../../../plans/2.5.0/evidence/engine/migration.md) · [Execution sequence](../../../plans/2.5.0/M-ENGINE.md#7-integrated-order-of-work)
