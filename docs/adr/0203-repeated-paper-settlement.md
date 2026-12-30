# ADR 0203 · Preserve the original order across repeated PAPER pauses

Accepted for private development on 29 December 2026 UTC. Extends [ADR 0071](0071-shared-paper-pending-ioc.md), [ADR 0074](0074-shared-paper-pair.md) and [ADR 0202](0202-paper-ownership-and-program-selection.md). [ADR 0068](0068-shared-paper-restart.md) still permits one reviewed installation with the other Workers stopped.

## Context

An ordinary managed PAPER Spot strategy can pause again after a verified release. The settlement proof once accepted only Journal epochs 1 and 2. A later acknowledged order could keep its reservation and settle correctly while the next review could never establish which Worker owned the decision. After activation the registry already points to the new Worker, so consulting its generation to identify an earlier purchase also fails.

## Decision

1. Keep the existing single acknowledged BUY IOC and two BUY IOCs from one decision. Require the original authorization, placement, acknowledgement, remaining hold and identity of every open order. Keep the original order timeline. A new order after a release must follow the verified prefix of that Worker and use its writer, generation and installation.
2. For a sealed order, [use the paused source](../../native/myrmeon-runtime/src/paper_shared.rs) through the first fresh decision. The active Worker cannot supply the former generation or its lower bound. A sibling retains its own identity and completed STOP.
3. [Reconstruct the pause](../../native/myrmeon-runtime/src/recovery/paper_settlement.rs) from the original opening and complete verified history. Only the latest adjacent pause and replacement can supply settlement for this release. Bind the pause prefix, actual writer end, replacement end, generation, order set and before/after ledger digests. Reconcile the independent account witness before reviewing a new release. A suffix alone cannot confer a right to trade.
4. Keep the original deployment and the most recent consumed Worker and Gateway approvals in the verification chain. Recheck these and the current pair at the [first shared placement](../../native/myrmeon-runtime/src/gateway_paper_review.rs). Adding unrelated approvals does not change the decision. Losing, duplicating, expiring or changing a required record prevents placement. No new approval action is required.

## Consequences

The second cold replacement can consider a new request only after the existing stop, checkpoint, settlement, account and grant checks succeed. A restart remains stopped. The original deadline, orders, cost and fill records survive. No replayed order, automatic resumption, concurrent release of siblings or LIVE change follows from this decision.

Legacy first-cycle evidence retains its format. A later pending source without the verified cursor cannot be reconstructed from an account total. The [mixed refusal rule](0192-mixed-paper-history.md) still belongs to the settled version 2 path. Special partial-fill and overlap fixtures keep their own eligibility rules.
