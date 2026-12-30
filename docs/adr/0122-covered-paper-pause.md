# ADR 0122 · Local PAPER pause and delivery

28 December 2026 · Accepted for controlled, isolated, synthetic PAPER only. Extends [ADR 0121](0121-isolated-program-worker.md).

[ADR 0152](0152-windows-paper-pool.md) extends concurrent ownership checks across controlled Windows directories. The original scope follows.

## Decision

The ordinary PAPER lifecycle has verified conditions for a different account, execution and source shape. Preserve its [pause](../../native/myrmeon-runtime/src/paper_pause.rs) and [resume](../../native/myrmeon-runtime/src/paper_resume.rs) checks. The controlled trading service owns a [distinct lifecycle](../../native/myrmeon-runtime/src/service/covered_paper.rs) over the existing covered program stream. Neither the default trading service nor the configured live paths expose this entry.

Bind the header, Worker binary, immutable lane ID and prior head. Hold exclusive process locks for the lane and the venue and wallet pair within the fixture directory. Each new UUID is a separate synthetic experiment. The lock prevents concurrent participation in that directory. It does not establish durable pool ownership across experiments, installations or external accounts.

For a clean pause, require a completed receipt in the current Worker session and no queued IOC. The Worker confirms the latest exchange and its state digests, then exits cleanly. Only then may the owner publish PAUSED. A premature pause request keeps the process alive and commits nothing. A running head left by process loss cannot be adopted. Reconstruct and check the exact economic cursor before reopening a pause. A CLOCK may post obligations while paused. The last delivered receipt and accepted decision stay fixed. Require fresh eligible depth after reopening.

[Review validation](../../native/myrmeon-runtime/src/service/covered_paper/authority.rs) uses the same approval row checks as the existing [Service manager](../../native/myrmeon-runtime/src/service_lifecycle.rs). Only synthetic fixture reviews are recognized on this route. Require the original deployment, distinct resume and gateway references, an exact paused head, the next generation and a common expiry within the deployment window. Persist the used references with the new head. Recheck the set before each active input and before publishing results, including after a no-order decision. The pause itself confers no authority.

Write an exclusive boundary record before durable head replacement. A stale head, missing current record or unconsumed newer boundary blocks the owner. Failure between writes requires investigation. Preserve an independent latest pin. STOP remains terminal for strategy decisions. A stopped owner without queued arrivals can post existing obligations on explicit clocks. If an IOC is queued, require independent evidence of its terminal outcome before any clock movement.

[ADR 0123](0123-covered-service-journal.md) adds a distinct database-bound experiment. This file-only protocol retains its original approvals and head format.

## Consequences

The laboratory profile isolates history, synthetic grants and process control. A new experiment needs a new directory. This owner does not use the production approval store, the ordinary managed checkpoint format or an external venue. The earlier PostgreSQL comparison remains separate. A combined Service and database recovery proof must preserve these conditions and show late facts and overlapping inputs before broadening eligibility.

[Procedure](../../TESTING.md#controlled-dated-service) · [Evidence](../../../plans/2.5.0/evidence/engine/covered-service.md)
