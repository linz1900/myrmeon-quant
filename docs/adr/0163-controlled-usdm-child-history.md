# ADR 0163 · Reconcile triggered USD-M children against the original execution record

Accepted 29 December 2026. Extends [ADR 0151](0151-controlled-usdm-execution-custody.md) for the private controlled reader.

## Problem

A whole-side stop has an algorithm ID. Its triggered MARKET child has a different numeric ID. The ledger records fills under the original algorithm. An [offline trigger](../../../plans/2.5.0/evidence/engine/usdm-child-cut.md) recovered the correct fill but the first controlled catalog understood only LIMIT IOC. Matching by client label or quantity would allow an unrelated order to stand in for that child.

## Decision

Keep version 1 unchanged for its original order types. Under the existing controlled feature, [the reader](../../native/myrmeon-runtime/src/binance/recovery/usdm_history.rs) can also require a version 2 catalog with three complete sorted pages per symbol. The additional page contains triggered whole-side STOP_MARKET parents. Its digest participates in both the stable catalog and the independent execution commitment. A version 1 commitment cannot validate a version 2 history.

The synthetic parent captures immutable copies of the executed entry, accepted stop and triggered stop with child before publication to the query store. Check the original submissions and bind the final execution set to account, run, venue, risk domain and quote. The reader requires a unique positive child for each trigger. Compare the parent against the original algorithm terms and authority, require the recorded activation quantity and check the FILLED child, execution identities, direction, side, amounts, fees and prices against the original order. Missing children, local leftovers or duplicate identities prevent certification. Unknown orders remain external. An index alone cannot add an order, correct a fill or issue a grant.

A startup still resolving an original order can commit independent corrections. It must defer the full comparison until a later cold pass over the corrected Journal. Final readiness requires a matching wallet and durable corrections. Preserve STOP.

## Boundaries

This deliberately adds a private history format and one bounded read per symbol. The closed synthetic execution engine shares a process with its observer. The observation does not cover events lost at source, parent loss, hedge mode, open orders, partial market children or an external exchange. No new user confirmation, Live adapter behavior, durable format or release feature. Revisit before broadening the closed catalog or changing the source of custody.

[Process and fault evidence](../../../plans/2.5.0/evidence/engine/usdm-linked-history.md) · [Procedure](../../TESTING.md#controlled-usd-m-child-history)
