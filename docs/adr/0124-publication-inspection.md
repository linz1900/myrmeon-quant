# ADR 0124 · Inspect a reserved input

Accepted for controlled PAPER experiments on 28 December 2026. Extends [ADR 0123](0123-covered-service-journal.md).

## Problem

A Service head at input six and a reservation for seven can describe two different economic states. If the Journal posted a delivery and the owner died before publishing the next head, retrying the input risks counting it twice. If the append never happened, projecting its effects would overstate available funds.

## Decision

Give a separate read-only process one canonical evidence bundle. The independent observer supplies the expected witness digest separately. The witness binds the lane, database identifier, prior head, complete marker chain, released input, exact archive length and content, and an independent reporting projection. Trust comes from retaining that observation outside the affected writer.

Rebuild only the original bounded PAPER history. Verify the active segment using the in-memory strategy evaluator or process a permitted clock while paused or stopped. Reproduce the expected hash of the reserved publication and compare all observed economic rows. A complete observation must end either at the published input or exactly one later. Reject a gap, extra row, changed event, unverified receipt or contradictory projection. The live variant also requires the original local files and a matching read-only Journal and SQL snapshot.

Return `RECORDED` or `ABSENT_AT_OBSERVATION`, the observed report, the last published input and the last published receipt cursor. Both results stay `FROZEN`. An absent row at a captured instant cannot establish a permanent cancellation. No candidate head, approval, new receipt, retry or state installation is returned.

[ADR 0125](0125-program-fees.md) extends the allowed passive observations to a fee on a prior strategy fill.

## Scope

Only a single reserved EVENT in the controlled dated format is eligible. This design assumes an independent trusted observer and bounded synthetic history. The offline observer cannot establish a later database state. The proof does not cover competing physical copies, a compromised observer, loss of all original evidence, ordinary venue history or the legacy shared Worker resume path.

[Procedure](../../TESTING.md#interrupted-publication) · [Evidence](../../../plans/2.5.0/evidence/engine/publication.md)
