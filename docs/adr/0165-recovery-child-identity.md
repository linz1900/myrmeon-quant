# ADR 0165 · Competing child orders during native recovery

Accepted for private development on 29 December 2026. Extends [ADR 0025](0025-order-identity.md) and complements [the independent USD-M catalog](0163-controlled-usdm-child-history.md).

## Decision

A logical order list or algorithm can have an economic parent ID and distinct matching-engine order IDs. Two logical orders can claim a child before there is any trade to compare. Keep the original parent in the ledger. During a [Binance recovery batch](../../native/myrmeon-runtime/src/binance/recovery.rs), also compare each validated child against other orders on that instrument. Consider all Spot list types in the same list namespace. Keep numeric execution orders distinct from list numbers and algorithm numbers. An execution order number is shared by children and standalone orders on that instrument.

Capture installed identifiers even when a later child read or trade page failed. Check the retained venue index for an owner outside the batch. Quarantine every current claimant to a conflicting identity before forwarding any of their trades, terminal evidence or close activations. Other instruments and independent orders can still reconcile. The controlled [Spot account comparison](../../native/myrmeon-runtime/src/binance/watch/reverse.rs) also checks whether a supposedly closed parent's leg still appears open, including under a different or absent list association.

The same negative check now includes identities from qualified denials or trigger links with unresolved status and the [unposted execution set](../../native/myrmeon-core/src/risk_records.rs). A pending payment can precede the acknowledgement and the booked lot. Check both order and trade identity before applying a competing observation.

These temporary comparisons provide negative evidence only. They confer no ownership, cancellation authority, resumption or permission to write. Nothing is appended to the order format. An original child not retained locally and absent from the current signed reads still needs independent evidence. See [scope and checks](../../../plans/2.5.0/evidence/engine/competing-children.md).
