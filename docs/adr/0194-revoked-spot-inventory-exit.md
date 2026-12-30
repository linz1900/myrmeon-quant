# ADR 0194 · Return free Spot inventory to the original desk after revocation

Accepted 29 December 2026 for controlled development under [G4](../../../plans/2.5.0/COVERAGE.md#g4-disposing-of-assets-after-revocation). Extends [ADR 0064](0064-revoked-desk-cash-exit.md) with a separate inventory operation. The flat cash rule continues to apply.

## Context

A strategy can receive specific lots from the personal desk. Revocation stops the grant from authorizing further transfers. A non-flat book cannot use the cash exit. Selling the asset or reviving the grant would change the operator's decision.

## Decision

Allow the existing local operator to request `EXIT_POSITION` only for an explicitly revoked `LIVE_CONTROLLED` Spot desk. Bind one original grant generation, allocation, instrument, base asset, exact positive quantity, financial revision and command identity to a review lasting at most 60 seconds. Expiry alone is insufficient. The ordinary capital interface cannot request this action. The request gives no right to place an order, renew the grant or choose a recipient.

Check the original contract deadline or closure, the source's orders, balances, obligations, deficit and settled lots again at posting. Apply the ordinary FIFO lot transfer and fee allocation rules. Preserve the fill references. The only destination is the original `desk-tickets` book. Its name in the destination allocation field is a receipt marker and creates no managed allocation. Cash, managed principal and the venue account stay unchanged.

Keep the credited quantity reserved until the exact Journal acknowledgement. Validate the command and movement together on recovery. A retry with the same command returns its receipt. The grant remains revoked. Ordinary transfers still require their original authority.

## Boundaries

The [Core implementation](../../native/myrmeon-core/src/core_position_transfer.rs) and [operator review](../../native/myrmeon-runtime/src/credentials/capital.rs) exclude real LIVE, derivatives and claims. This operation adds no step to ordinary order entry and supplies no generic liquidation or withdrawal authority. The later [funding page](../../../plans/2.5.0/evidence/engine/inventory-exit.md#funding-page-follow-up) sends the same independent operator request. It adds no personal-account permission.

[Controlled evidence](../../../plans/2.5.0/evidence/engine/inventory-exit.md)
