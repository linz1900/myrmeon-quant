# ADR 0076 · Confirm an unfilled cancellation after order loss

Accepted for private controlled Spot fixtures on 27 December 2026. Extends [ADR 0075](0075-controlled-spot-history-continuity.md) and its independent origin and statement requirements.

## Decision

The first complete statement that explains a missing open order still retains its last quarantine amount. The controlled caller may select a single native symbol and order ID for [confirmation](../../native/myrmeon-core/src/spot_cancellation.rs) at a newer complete cut. Require a second independently pinned statement equal apart from its observation boundary, unchanged claims and wallet contents, and an exact decomposition of all remaining native locks. An active order, an external alias, a stale observation or any execution disqualifies the target. Only an acknowledged CANCELED or EXPIRED order with zero cumulative execution can qualify.

The next inventory event records the cumulative set of retired native keys and the recomputed projection digest. Full replay derives the same removal from the previous cut. A checkpoint verifies retained key membership against both the historical terminal and its original owner. An old statement cannot restore authority or make a retired order reappear. The last hold may leave an empty projection. Unranged quarantine still applies.

## Consequences

The correction removes one external principal and its fee estimate together. It does not credit a ledger, settle another order, post a trade, mint an approval, submit a cancellation or resume a Worker. Unknown external orders and partial executions still require separate evidence. Any change to the statement during confirmation requires a fresh observation first. Independent archive provenance remains a caller responsibility. No production importer or desktop action is introduced.

