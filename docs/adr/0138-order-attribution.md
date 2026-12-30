# ADR 0138 · Attribute account orders at admission

28 December 2026 · Accepted for private development. Extends [ADR 0019](0019-account-activity.md).

## Context

An order can remain visible after its strategy receives a new contract. A name can be reused or even be identical to the personal order label. A request without an admitted order still needs its own status. Account visibility must preserve the original scope of every action.

## Decision

Keep the existing revision-bound account index and its order ranks. Project the capital ownership saved for the logical order only when it agrees with the order's recorded strategy. Preserve the existing native and historical identifiers. The label `manual` belongs to the presentation of a personal request. Never substitute it for a missing owner.

For a linked personal order, require unique matching request and order IDs in both directions. Verify action availability and current state separately. Keep strategy orders read-only here. Retain unassigned and external observations as separate rows. Invalidate later pages on a change of account, scope, writer or revision.

A link selects the original instrument, strategy, contract, version, allocation, grant and account service. A single matching local receipt identifies a candidate for a scoped status read. Check the returned order and current or historical scope before showing verified status. On ambiguity show only the recorded ownership. Never substitute the active contract. Contract controls remain separate.

## Consequences

There is no new authority, lane, order writer, checkpoint format or request to the venue. Registered account activity and the historical record browser retain their existing availability limits. A combined contract ledger and full desktop qualification remain open.

[Account evidence](../../../plans/2.5.0/evidence/engine/account-orders.md) · [Operator guide](../manual-live.md#finding-the-original-strategy-in-250-development)
