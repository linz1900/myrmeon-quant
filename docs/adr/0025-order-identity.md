# ADR 0025 · Separate native identity, order state and ownership

26 December 2026 · Accepted for private development. The account inventory writer and in-process personal review remain controlled experiments.

## Problem

A lost reply can leave a sent order without an acknowledgement. An already acknowledged order can also become uncertain while its native ID and reserve remain installed. Treating these as the same missing identity can duplicate a debit. Accepting the first of two claims to one ID can release a different order's reserve.

This extends [session evidence](0022-session-evidence.md) and [recovery scope](0024-recovery-proof.md). It preserves [ledger ownership](0002-unified-account-ledger.md), [Spot lot order](0005-fifo-execution-order.md), [obligations after exit](0006-zero-equity-valuation.md), [funding boundaries](0016-contract-funding.md) and [market fee ownership](0018-market-fees.md).

## Decision

Recover from the replayed market definitions. Check each local liability before applying verified acceptance, fills or terminal facts. Preserve a prepared Polymarket hash as a candidate even if lookup fails. A prepared record alone proves neither transmission nor acceptance. Competing native identities disqualify all claimants. Exclude disputed orders from point monitors for this recovery epoch. Continue independent reads for unaffected orders. Resolve a conflict through fresh recovery.

For an outstanding standalone Spot order, require the signed response to specify standalone membership and agree with the original terms and complete cumulative history. A verified OPEN can restore an acceptance. When positive fills are already booked, preserve the partial state and remaining reserve. Journal a separate acknowledgement with provenance `recovery-native-open:partial-v1` for the correction. Keep the interpretation of old acknowledgements. Reapplying a matching observation cannot add quantity or a second reserve.

A controlled account-wide Spot cut can establish a native obligation without a local order. Match an indexed local identity first, even in UNKNOWN. Count its existing reserve once, keep uncertain resources unavailable and require fresh confirmation and a new cut. An unmatched external obligation belongs to the account. A copied alias, equal terms or a wallet lock does not identify an owner. A missing order on a later page cannot discharge it. Historical allocation and transfer of prior effects remain open work.

## Compatibility and rejected alternatives

The original fixture writer emitted `myrmeon-spot-inventory/3`. [ADR 0045](0045-spot-order-reserves.md) supersedes its per-asset calculation and writer version, retaining this identity decision and the v3 reader. Readers select the calculation by event schema and retain the previous snapshot container. V1 holds can be imported once. V2 projections must continue to verify exactly, including a previously doubled hold. Only a clean v2 cut can advance automatically. An existing collision requires explicit repair. Older-reader handling of the new acknowledgement and inventory needs upgrade and downgrade qualification before deployment.

Choosing a first responder, treating UNKNOWN as an empty index, or rebuilding an owner from equal economics can release another claimant's reserve or inflate a debit. Replaying old events with a new interpretation breaks previously verified projections. A page gap, unexplained disappearance or unsupported fee remains restrictive. No new synchronous per-placement write or send retry follows from this decision.

[ADR 0026](0026-recovery-capacity.md) applies the same liability criteria to bounded observation and active market selection.

## Evidence and review

[Validation](../../VALIDATION-2.5.0.md) records synthetic signed peer, TLS, PostgreSQL and replay cases. Revisit before enabling account inventory or in-process rechecks outside the controlled profile. Require venue-specific coverage guarantees, bounded resource decisions through concurrent changes, independent attribution, one transfer across a crash, and compatible backup and downgrade behavior.
