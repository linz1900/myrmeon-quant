# ADR 0093 · Covered security and currency delivery

28 December 2026 · Accepted for bounded synthetic Core experiments

## Decision

Keep one [DomainLedger](../../native/myrmeon-core/src/ledger.rs) per synthetic account. The [delivery owner](../../native/myrmeon-core/src/delivery.rs) assigns all opening money to non-overlapping strategy books and accepts only BACKTEST and PAPER. A definition chooses cash-security/1 with whole shares and one following business date, or cash-fx/1 with zero to two following dates. Require one canonical venue, wallet, common quote and calendar. A base occurs once. Bind the exact effective dates, tick, step, fee rule and calendar in the trusted contract. An opaque listing ID selects the terms. There is no ticker dispatch or fallback to the [immediate spot contract](0092-bounded-local-cash-extension.md).

Use one trade identity scoped by mode, venue, wallet, listing and native trade ID. The content digest additionally binds the strategy, direction, quantity, price and times. A repeated identity with different contents fails. Each synthetic order executes once at the supplied time as a taker. Validate the current session, post-halt depth, visible time, age, exact grid and selected policy. Acquire a buy hold covering rounded-up principal and the larger fee estimate, then release any excess after confirmation. Reserve sold units in full and deduct the fee from rounded-down proceeds. Reject a nonpositive receipt. Require a single quote fee tier in this owner until historical volume is independently bound. No conversion or inferred rebate.

## Accounting and clock

A hold remains part of the posted assets. The owner records a linked payable and receivable and reports posted total minus payable plus receivable from trade time. Incoming assets and outgoing holds cannot fund a second trade. Reserve use and both postings succeed or fail together. The existing settlement_due represents an actual deficit. Treating a fully covered payable as debt would understate exposure and trip unrelated safety checks. The conservative gross ceiling includes all inbound commitments even if a later debit could free capacity. Exercise the exact future posting order on a staged copy before accepting a new obligation. This bounded check is linear in outstanding deliveries per execution and can make a full reconstruction quadratic.

Use a separately supplied cut for dated delivery. A due obligation blocks another execution until the cut is recorded. Ties follow admission order. Security buys record the original time and fill ID in the surviving lots. Sales preserve the attributed entry fee alongside the ledger result. Subtract that entry fee once when reporting net realization. Currency exchanges have no security lots. Value the complete set of allocated books using explicit visible conversion evidence. A partial value never supplies buying power.

## History and limits

Use [local-delivery-history/1](../../native/myrmeon-core/src/delivery/history.rs) only with the independently supplied original contract and prefix digests. Fold every fact from the opening balances, recompute the clock, pending legs, sale results and ledger, and compare the entire image. Reject inconsistencies even under a new image digest. A digest supplied by the same mutable source cannot establish authenticity. Reserve the final one of 4,096 facts for discharge. Distinguish a valid zero cut from no cut yet.

Changing the product Journal or adding a second spendable balance store would require migration and coordination evidence. This private history grants no authority and changes neither format. Revisit before bounded history compaction, multi-venue custody, independently timed admission and fills, standing orders, historical tier selection, delayed fee integration, open-ended halts, corporate actions or production performance qualification.

[Evidence and tests](../../../plans/2.5.0/evidence/engine/delivery.md) · [Accounting model](0002-unified-account-ledger.md)
