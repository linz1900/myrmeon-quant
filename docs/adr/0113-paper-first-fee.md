# ADR 0113 · First quote fee on a settled PAPER buy

28 December 2026 · Accepted for a private Core experiment · [Worker gate](../../../plans/2.5.0/M-ENGINE.md#shared-worker-and-the-first-fresh-decision) · [Worker predecessor](0112-paper-snapshot.md) · [Private delivery model](0107-reported-covered-fees.md)

## Context

A confirmation of a known debit cannot establish what should happen when the amount arrives for the first time after a purchase. A missing fee asset already has separate recovery semantics. The original VenueReport and OMS fill must remain verifiable when the same tape returns. A terminal order can have no remaining order reservation and still owe evidence of its fee.

## Decision

1. Keep the old readers, explicit zero, admission reserve and `TRADE_FEE` confirmation. Only an explicit [adapter call](../../native/myrmeon-core/src/paper_quote_fee.rs) selects an unreported quote fee. Expose the writers only in unit tests and with the new, off-by-default `myrmeon-core/paper-fee-fixtures` feature. Require PAPER, ordinary Spot, a buy's final exact-quantity execution, a pre-bound venue order, gross principal, original zero fee in quote, and no desk source or capital allocation at selection.
2. The [simulated execution checker](../../native/myrmeon-core/src/simulation.rs) computes the remaining cumulative ceiling at the original precision after prior paid fees. Move that much of the order reservation to the exact native fill without moving cash to free or recognizing debt. Even zero requires a report. Keep both a pending status in the settlement and a versioned hold in the [fill payload](../../native/myrmeon-core/src/core.rs). A fresh settlement must carry the actual terminal event for the same order, execution and release. A later Journal head by itself proves nothing about that terminal.
3. Bind the native scope, client, venue order, logical order, owner, asset, original execution digest, sequence and estimate. A first fee is a canonical nonnegative absolute debit with a distinct fact ID and observation time. Validate the complete page before publication, collapse exact duplicates, and reconcile the resulting wallet in a private candidate. A missing fee, inconsistent page, incomplete history or wallet mismatch fails the attempt. Conflicting first reports against a recorded charge retain the original accounting and issue a scoped conflict. The caller must preserve the conflict and keep recovery blocked.
4. Consume the actual fee from its hold and release the difference. Update the strategy fee total, the untouched FIFO entry fee, the order's indexed buy fees, the [performance projection](../../native/myrmeon-core/src/performance.rs) and group occupancy. A positive or zero report advances revision once. Keep the original fill intact. The separate observation records consumed and released amounts. Full replay and both image readers check the same evidence. Pending fees enter recovery, reservation, retirement, capital and admission checks and leave performance partial.
5. Only a nonempty fee book selects `myrmeon-core-paper-quote-fees/1`. Retain the prior base schema inside it. A default build rejects this new hold. Do not strip the marker, map it to legacy zero or downgrade the state. Roll back only to an independently verified earlier history that has no such experiment. Keep each experiment isolated from ordinary runs.

The [managed experiment](0114-managed-paper-first-fee.md) adds a controlled delivery adapter, a separate paid prefix and a wallet-only recovery check. It keeps the original feature boundary.

## Limits

This decision concerns the shared economic ledger. The separate [delivery experiment](0107-reported-covered-fees.md) already tests corrections and rebates under other rules. The new proof covers an unsold original lot, a fee within its ceiling and a fee-only account page. It does not authorize a new Worker, a different model, a traded account or a migration. It adds no default runtime wiring. See [tests](../../TESTING.md#first-quote-fee-on-a-paper-buy) and [recorded results](../../../plans/2.5.0/evidence/engine/first-fee.md).
