# ADR 0090 · Validate a later controlled Spot allocation against earlier placements

Accepted on 28 December 2026 for private synthetic tests. Extends [ADR 0083](0083-controlled-spot-capital-history.md) and [ADR 0085](0085-controlled-spot-custody.md).

## Why preserve two balance views

The first placement seals a cash-only opening. The desk can later allocate another part of its free cash under the same Grant while older bids still reserve principal and fees. Replacing the original opening would change the historical funding behind those bids. Reusing its initial balances after a new allocation would return money to the desk that a fourth book already owns.

## Decision

Keep funding/1, funding/2, capital receipts and the original placement records in their existing formats. The [reader](../../native/myrmeon-core/src/spot_capital_proof.rs) checks one additional shape in funding/2. An initial authorization and two distinct allocations precede two first activations. Three sealed bids from three distinct books, including the desk, must precede one final allocation to a new, inactive strategy under the original Grant. The final book cannot permit additional principal in this profile. The desk's principal review still refuses a top-up to an active book with an outstanding order. No contract is created for the new allocation.

Verify the opening cash split and its allocation head before processing the final link. Validate each placement against its own admission revision and the head available at admission. Check receipt identities, Grant scope, time, principal and Task limits, rotation policy and the exact resulting posting. Require a conservative desk hold for the original manual limit bid. Use the historical price, quantity, fixed-point rounding and the 10 basis point fee bound from the controlled manual terms and market specification. Confirm the original writer's free cash after the allocation, preserving that reservation.

Derive the later split of total cash for the stopped observer. The account inventory already carries the holds. Deducting them a second time from this split would understate assets. Require the observer configuration and every ledger commitment to match. The [archive importer](../../native/myrmeon-runtime/src/recovery/spot_archive.rs) and [settlement reader](../../native/myrmeon-core/src/spot_buy_recovery.rs) check the clock boundary. A wallet at or before the new allocation, a statement with a nonzero start cursor or wrong end time, or a trade in any symbol at or before the new allocation invalidates this use of the cash split. A tie has no established order.

## Safety and compatibility

The trusted synthetic parent retains the pre-allocation and post-allocation Journal prefixes before stopping the original writer. It checks the overlap, the extra durable command and the absence of fills or terminal records on that writer. Only the complete independently sealed input may support the later projection. A stale but self-consistent funding head cannot supply the new commitment. Failure leaves import blocked. No replacement creates a new order, approval or Worker. A matching client tag still cannot assign the fourth external bid.

The prior reader refuses the extra capital suffix. Preserve the originals for forward recovery. No writer migration or rollback to earlier cash is authorized. The fixture assumes comparable local clocks and one independently retained capital history. It does not prove production time ordering, arbitrary funding sequences, revocation, transfer, new manual orders after activation, multiple writers or history completeness outside the synthetic scope.

[ADR 0115](0115-controlled-spot-later-bid.md) extends this controlled case by one later bid and a separately interrupted response.

[Process evidence](../../../plans/2.5.0/evidence/engine/origin.md#a-later-allocation-while-three-bids-remain-open) · [Controlled checks](../../TESTING.md#historical-spot-ownership-after-order-loss)
