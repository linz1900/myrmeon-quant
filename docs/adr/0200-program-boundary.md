# ADR 0200 · Verify the predecessor of a stopped program change

Accepted for private development on 29 December 2026 UTC. Extends [ADR 0169](0169-controlled-archive.md) and [ADR 0009](0009-ledger-forward-recovery.md).

## Decision

A binary replacement changes the historical inventory digest. Accepting a replacement digest on its own could rewrite the original economics. Equating an installed version label with the original program has the same problem. Preserve the existing same-manifest reader and add a second [observation](../../tools/closed_archive.py) format for a stopped, controlled copy.

- The observation binds the original copy, both manifest digests, the published comparison and the original last sequence, event and Journal digest. Verify the actual two STOP cuts, all five histories and the exact prefix. A later observation must advance that prefix. Require the original comparison bytes and unchanged or append-only outside histories.
- The [archive reader](../../native/myrmeon-runtime/src/bin/myrmeon-control/archive.rs) checks both inventories independently. Allow program substitutions and new cuts. Require identical scope, event schema, configuration, model and feature pins, strategy artifacts, schedules, rule revisions and every earlier cut. A missing object in the new inventory fails even when an earlier directory contains it.
- The [checkpoint comparison](../../native/myrmeon-core/src/migration.rs) still requires full replay, extension of the earlier image and the later checkpoint plus tail to agree. Only a private copy can be returned. A successful comparison supplies no write authority. No archived binary is executed.

## Limits and review

Capturing both inventories costs additional space. It avoids a dependency on the selected installation and leaves the originals readable. This does not prove the source of the recorded observations or permit a change of economic rules in the middle of a run. Revisit with a versioned reader before supporting those transitions. See [operator procedure](../closed-copy.md), [native regression](../../native/myrmeon-runtime/src/bin/myrmeon-control/archive.rs) and [private comparison driver](../../../plans/2.5.0/harness/qa_forward_closed.py).
