# ADR-0143 · Find historical fills without a local order ID

Accepted on 28 December 2026 for controlled native prediction recovery. Extends [ADR-0142](0142-prediction-wallet-inventory.md).

## Decision

The absence of a working order cannot exclude a fill. Scan the wallet's trade pages once per registered condition, including rolling claims. Use the list to find transaction hashes. Inspect the corresponding wallet logs on the bound exchange and use the existing finalized receipt verifier before accepting any execution. Group repeated indications by transaction and match the native transaction and log, order hash, economic intent, instrument, side, position, quantity, gross consideration, execution price and pUSD fee. Keep integer receipt amounts separate from the rounded price.

Build the expected set from retained fills and the current direct recovery proof. Each expected execution must appear once. Treat a different execution on a known order or a conflicting intent as unverified. Report an unmatched, verified execution as external without booking it. An incomplete scan, unmatched external fill or conflict prevents a positive recovery verdict. Unresolved direct identities already block the verdict. Defer classifying those identities until a fresh controlled personal recheck can prove both the working orders and the fills.

## Scope and cost

The adapter limits a scan to 128 pages, 2,000 discovery rows, 128 transactions and 2,000 unique fills. A page cursor is limited to 1,024 bytes. Each row allows up to 128 maker legs. Each receipt allows up to 128 wallet orders. At most 32 external fills appear in diagnostics. A limit violation discards the comparison. A failed late snapshot or recheck backs off from two to 32 seconds. The Service still checks its generation, durable head, deadline and both stops. Snapshot work includes traversing local orders, including those with no fills.

The [controlled experiment](../../../plans/2.5.0/evidence/engine/prediction-history.md) establishes detection when the peer supplies the transaction. A terminal page is insufficient proof that the peer exposed all orders or every account market. Do not elevate reverse coverage, infer ownership, settle an outstanding charge or change trading authority. No Journal migration or production history endpoint is introduced.
