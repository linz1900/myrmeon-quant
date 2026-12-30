# ADR 0059 · Check controlled Spot order history during Service recovery

Accepted for controlled development on 27 December 2026. Extends [ADR 0058](0058-controlled-spot-order-continuity.md) and retains [ADR 0054](0054-history-consistency-and-pause-origin.md).

## Problem

A synthetic closed account can use the wallet response as an assertion of complete history. The independent-sale peer admits anonymous venue orders. A wallet from that peer describes balances but cannot establish whose orders exist or what was omitted. During the first process test, a restored sequence of 24 produced an additional in-memory event and a positive account history flag despite two unresolved bids. Other checks prevented trading.

## Decision

The two controlled fixture features select [native history checking](../../native/myrmeon-runtime/src/binance/watch.rs) for a synthetic Spot account when the loopback key, the replayed grant for fixture UID 7819 or either file from ADR 0058 identifies the fixture. A filesystem error checking for a record also selects the conservative path. Keep point-order results and the reverse inventory comparison. Suppress the implicit closed-account witness. Any separately configured external account proof still has to pass its existing validation.

During [Service startup](../../native/myrmeon-runtime/src/service.rs), use the actual Journal position and digest supplied to recovery. Compare the replayed Core with that position before the [ordinary signed scan](../../native/myrmeon-runtime/src/service/independent_spot.rs). A conflicting observation leaves the previous pair unchanged. Distinguish an order identity contradiction from storage, binding, replay and acquisition failures. Carry every failure into the native liability verdict. The standalone controlled restore helper lacks this Journal pin and cannot certify the new path.

A matching scan updates the saved facts and pins their digest in the new Runtime. It creates no counted acquisition, independent sale, Worker authorization or release of capital. A missing pair cannot be initialized after epoch one. Waiting until the next strategy proposal to check the record would allow an earlier recovery verdict to rely on the closed-account assumption.

## Limits

This adds bounded reads on selected fixture restarts. A history endpoint failure may delay or deny recovery. The normal writer path and LIVE behavior are unchanged. Keep the account fence until opening, retention, completeness and concurrent writer assumptions have independent evidence. The replayed grant also selects the check when both files disappear and the key changes. A coordinated rollback of both records after process loss remains outside this guarantee.

[Procedure](../../TESTING.md#controlled-spot-service-restarts) · [Process evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md#controlled-spot-service-restarts)

## Subsequent restricted test

[ADR 0063](0063-recovered-independent-spot.md) adds separately approved test-only authority after a matching recovery. The history comparison by itself remains read-only.
