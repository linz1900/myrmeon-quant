# ADR 0204 · Extend a PAPER order range without changing its owner

Accepted for private development on 29 December 2026 UTC. Extends [ADR 0202](0202-paper-ownership-and-program-selection.md).

## Context

A busy writer could exhaust its only reservation. Changing the namespace, resetting to the largest observed order or issuing a second reservation on a lost reply could reuse a client ID. A separate crash can leave the new lease beside the previous epoch.

## Decision

1. The existing opted-in local PAPER Spot writer may stage one adjacent decimal range when the outstanding Journal work has cleared. Keep the original account, namespace, writer, stream and opening. Prove the predecessor with its released event and local marker. A successor uses version 2. The first range retains version 1.
2. Keep the old confirmed tail usable. Admit a whole batch in memory or reject it before any hold. Cancel actions consume no ordinal. A known decision can still reach the original deduplication and payload checks. Enable the new interval only on the matching released Journal row and verified local marker. Bound local marker retries to that row. A mismatch fences allocation.
3. Retire the full tail when replacing a writer. For a previously pinned writer, durably record both lease identities, the former epoch, the candidate fence and independent history cut before changing the lease. Reconcile that exact transition against the replay and paired simulator evidence before finishing an interrupted handoff. Remove the intent only after verifying both files.

## Consequences

No synchronous database lookup is added to placement. Loss of the original reservation or conflicting evidence still blocks issuance. A renewal requires a reader that understands the new event. Existing legacy and tagged lookups do not authorize a fresh native slot or an account migration. See the [allocation](../../../plans/2.5.0/evidence/engine/10-client-core.md) and [Service](../../../plans/2.5.0/evidence/engine/10-client-session.md) records.
