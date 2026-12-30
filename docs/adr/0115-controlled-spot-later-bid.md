# ADR 0115 · Recover a second desk bid across a capital allocation

Accepted on 28 December 2026 for the local controlled Spot reader. Extends [ADR 0090](0090-controlled-spot-later-allocation.md) and [ADR 0085](0085-controlled-spot-custody.md).

## Problem

A desk can have two simultaneous bids with identical prices and sizes on opposite sides of a capital change. Grouping receipts by book discards one request. Charging both holds at the time of the draw changes the original capital receipt. Accepting a placement from a later client tag alone also assigns an outside bid to the desk.

## Decision

Keep the existing funding and origin formats. In the previously accepted six-link allocation history, allow a single further personal BUY receipt under the final head. The [capital projection](../../native/myrmeon-core/src/spot_capital_proof.rs) still requires all three early bids from distinct books. Their admissions and acknowledgements must precede the final allocation. The later desk admission revision and ACK time must each strictly follow it. Every admission uses its own capital head and the full request or proposal. Require distinct original native keys, clients, logical orders and manual requests. Respect any explicit original ticket cap on rounded principal before computing the fee.

Recompute the allocation receipt with the earlier desk reservation only. Check that the desk remainder funds both reservations, including quote fees. Pass the cash split before holds to the ledger. The quarantined inventory accounts for each hold once. Wallet observations and trades must be strictly later than the allocation and every retained ACK in that profile. The [archive reader](../../native/myrmeon-runtime/src/recovery/spot_archive.rs) uses the full independently retained set even when an observation has discovered only some origins.

A genuine lost fourth reply leaves three retained ACKs. Both unverified native orders stay external. The independent custody check rejects removing an ACK that the parent actually retained. A changing local archive pin cannot manufacture a different original set.

## Limits and rollback

The stopped observer has no trading lease. The previous reader refuses the extra receipt. Retain the newer evidence and use a capable reader for forward recovery. The local parent and comparable synthetic clocks are explicit assumptions. Review this contract again before adding active-book top-ups, transfers, revocations, additional writers or a new history provider. [ADR 0118](0118-controlled-spot-revocation.md) covers a final revocation after four receipts.

[Process comparisons](../../../plans/2.5.0/evidence/engine/late-manual.md) · [Procedure](../../TESTING.md#later-desk-bid-after-allocation)
