# ADR 0079 · Settle successive controlled Spot batches

Accepted for private controlled development on 27 December 2026. Extends [ADR 0078](0078-controlled-spot-buy-settlement.md) for successive batches, manual requests and sales. Its original single strategy buy format remains readable.

## Decision

Keep one account ledger and the existing recovery observation. In [the posting path](../../native/myrmeon-core/src/spot_buy_recovery.rs) the new receipt uses policy `owned-spot-executions/2` within the existing evidence field. Store the immutable funding archive, cumulative paid keys, newly selected keys and settlement boundary. Only an exact repeat of the last request at the same boundary can be acknowledged without a new event. Mixed old and new selections, omitted trades, a changed opening and any pending fee fail before publication.

Each correction begins with a new statement observation and requires confirmation at a later cut with an unchanged wallet, statement and claims. Reconstruct the previously settled ledger from the opening and already accepted executions. Compare it to the current ledger before staging the full cumulative posting. All fill evidence must be covered at payment. Remove only the newly paid overlapping holds. Keep every other principal and fee estimate. A new closed interval cannot supply a missing earlier trade or change a confirmed commission.

## Personal identity and sales

The original controlled writer explicitly marks the reserved personal cash book if it has no capital contract or allocation. [Personal evidence](../../native/myrmeon-core/src/spot_origins.rs) must bind the original request, its digest, terms, generation, account and logical order ID derived in the original risk domain. Earlier evidence without complete terms cannot support manual payment. During empty-prefix quarantine, retries cannot register a new personal request before the historical claims arrive. No request, execution permission or grant is reinstated.

In native execution order, a sale reserves and consumes only the named book's available base. Use the ordinary FIFO operation, realized profit calculation and quote commission. A sale cannot consume a sibling book, a desk lot or an externally held balance. Observations of already settled trades continue through the duplicate guard before suspense.

## Limits

Only confirmed fully filled standalone Spot LIMIT GTC orders with quote fees, a cash-only opening and independent fixture pins are covered. This does not authenticate external statements, handle later corrections to a final fee, settle every partially filled terminal or provide a production importer. The account remains in quarantine. These private fixture writers are not an authorization mechanism. [ADR 0080](0080-controlled-spot-partial-terminals.md) extends this policy for certain partial terminals and explicit zero commissions.
