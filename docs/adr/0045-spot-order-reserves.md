# ADR 0045 · Per-order reserves in controlled Spot inventory

Accepted for private 2.5.0 development on 26 December 2026. This changes the fixture writer and the calculation used to verify its events. [ADR 0025](0025-order-identity.md) continues to govern identity, conflicts and legacy replay.

## Problem

The v3 projection took a maximum per asset after summing local orders. A favorable partial execution can leave a larger hold than the current cost of the remainder. Netting that surplus against a fee increase on a different order lets one book appear to fund another. A controlled counterexample reported 0.275 USDT usable with a 0.625 USDT deficit. The account gate was closed throughout.

## Decision

For each verified local order, bind the asset and amount still reserved by that order to its inventory basis. A buy uses quote cash. A sale uses base quantity. Keep the entire ledger reservation, including obligations outside the matched set. Add the positive difference between each matched order's remaining debit at the observed fee bound and that same order's reservation. Reject the wrong asset or a matched sum exceeding the ledger hold. Use checked fixed-point arithmetic.

Add external principal and its independent fee reserve. Credit venue lock overlap against covered principal only, at most once. A resource deficit leaves usable amounts unavailable. A bounded open-order and balance observation still lacks independent execution history. It cannot grant a write, transfer ownership, release a hold or book a fill.

An asset-wide maximum loses per-order ownership. Adding every new debit on top of all reservations charges principal twice. Automatically releasing the surplus would change the ledger without settlement evidence. The selected [calculation](../../native/myrmeon-core/src/spot_inventory.rs) adds two fields per indexed order to the projection basis and no synchronous storage step to the execution path.

## Compatibility and limits

The controlled writer emits `myrmeon-spot-inventory/4`. Verify v2 and v3 events with their original formulas and digests. Preserve the previous image container and historical figures, including prior overstatements. Keep old observations restricted. An upgrade requires a strictly later compatible venue cut and the previous event link. Reject same-cut reinterpretation and downgrade. Existing identity conflicts still require explicit repair. No deployment or downgrade of an installed service was tested.

[Regression evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md#per-order-reservation-floor) includes the old projection digest and the new deficit. Reconsider independent admission only after proving complete history, disjoint dependencies, fresh execution authority and an actual controlled first write with negative controls at the same boundary.
