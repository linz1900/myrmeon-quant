# ADR 0225 · Preserve capacity across a local reservation

Accepted for development on 2026-12-31. Extends [ADR 0224](0224-desktop-review-continuity.md) from confirmation to the first write.

## Observation

A wallet observation began before a second Worker reserved cash and returned before the first write. The watch invalidated both the quote and the outcome. An idle decision could also invalidate every asset because its action had no instrument. The gateway proved non-delivery and released the hold. The caller continued waiting for an acknowledgement.

## Decision

Keep the full asset version for inventory evidence. Derive a second per-asset watermark from the same live and replayed events for changes other than new local holds. An exact idle receipt touches no asset. Opening an account-funded attribution book with zero principal and net inflow, no credit and no symbol registration changes authority without moving any asset. The original grant and strategy lease remain mandatory. Unknown scope and restoration floor both histories. Neither index changes the journal format.

For a managed resource read that crosses only local holds on an asset, rebuild capacity against the observed balances and the complete current set of obligations. Preserve prior deficits. The new holds receive no venue credit. A crossed asset cannot advance inventory confirmation. Record the most recent overlapping sequence interval on the account watch. Transport, acknowledgement, cancellation, release, fill and unresolved changes still invalidate affected observations. Epoch, authorization, age, STOP and first-write checks remain in force.

## Consequences

No retry or longer lease is required. A crossed read can require a full exposure calculation. The extra index scales with tracked assets. A restored writer needs a new observation. [Testing](../../TESTING.md) separates concurrent runs from actual overlap evidence.
