# ADR 0078 · Settle controlled Spot buys after losing the order prefix

Accepted for private development on 27 December 2026. Extends [ADR 0075](0075-controlled-spot-history-continuity.md) and [ADR 0076](0076-controlled-spot-unfilled-cancellation.md) for a terminal buy with independently preserved cash allocations.

## Decision

Use the existing domain ledger and the same inventory transition for the debit, FIFO lots, fees and removal of the overlapping historical hold. Recovery has no surviving local order or prepared mapping. It must not create a synthetic order, approval or replacement strategy session.

The original controlled writer saves a separately pinned cash allocation snapshot before sending. A replacement starts with cash allocations only. Require the same canonical opening ledger, account, native UID, writer predecessor, task, book and capital ownership tuple as the pre-loss evidence. Require two consistent complete statement cuts, confirmed commissions, exact native locks and post-settlement wallet totals. Each selected order must have a carried hold and a unique original ACK. Reject a missing book, another open obligation selected for release, a partial statement, insufficient book funds or an unrelated execution in the initial settlement cut.

[Core](../../native/myrmeon-core/src/spot_buy_recovery.rs) stages the posting in native execution order and validates the full event before publishing any changes. The immutable selection is part of the observation proof. The original order and trade rows remain available for full replay and compact checkpoint checks. Lookup uses the recorded native symbol and trade ID before an observation can enter suspense. A repeated trade must agree with the paid economics. An unrelated later unclaimed trade remains in suspense.

## Boundary

[ADR 0079](0079-controlled-spot-settlement-batches.md) extends the original controlled boundary below. It retains the original buy evidence format and adds successive payments, manual terms and sales.

Only one explicitly selected batch of fully filled strategy BUY orders with quote commissions is eligible in the controlled empty-prefix lane. No importer, grant recovery, automatic trading or production trust anchor is provided. Manual settlement, sales, further batches, different commission assets, live history completeness and independent acquisition of the funding and history pins remain open. The account continues under the unranged quarantine.
