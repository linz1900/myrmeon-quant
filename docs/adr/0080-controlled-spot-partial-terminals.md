# ADR 0080 · Preserve open quantities and settle partial terminals

Accepted for private controlled development on 27 December 2026. Extends [ADR 0079](0079-controlled-spot-settlement-batches.md) in empty-prefix quarantine.

## Decision

A later internally consistent statement can put a fill after the time at which the open order already reported it. Keep the [unverified observations](../../native/myrmeon-core/src/spot_open_prefix.rs) in the existing inventory event, keyed by the digest of the native order identity. For each distinct cumulative quantity preserve the earliest order update and the last observation. Require monotone progress and cap the total number of intervals. A full statement through the current observation must match every boundary and include every observed identity before those intervals can be discarded. An old checkpoint can seed only the last surviving open view. Earlier overwritten intervals are unknowable.

Use [posting policy](../../native/myrmeon-core/src/spot_buy_recovery.rs) `owned-spot-executions/3` for new payments. Accept a canceled or expired standalone LIMIT GTC only for a strictly positive execution below original size. Keep principal and estimated fees reserved until the existing independent confirmation checks succeed. Pay the actual fills and their final quote commissions once. A zero commission requires explicit finality in the controlled statement. A cancellation without execution continues through separate retirement. Preserve older receipt semantics on replay and refuse downgrade after a version-three payment.

## Consequences

The open evidence grows with changes in cumulative quantity. At the bound, obtain complete history before accepting further growth. An omitted order, a shifted execution or a pending commission must not free funds. Coverage depends on an independently pinned fixture and the retained opening ledger. The changes grant no trading authority and do not establish completeness of external exchange history.
