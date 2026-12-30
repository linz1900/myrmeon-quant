# ADR 0005 — Settle spot FIFO lots in execution order

**English** · [简体中文](0005-fifo-execution-order_CN.md)

**Status** Accepted (retrospective). Commit `c40affd` ordered pending settlements, `df450ac` protected settled history, and `101d05c` allowed late buys to precede intact lots.

## Context

Binance Spot FULL responses and individual trade reports can arrive out of order. Suppose a strategy buys one unit at 100, buys another at 110, then sells one at 105. Before fees, FIFO realizes **+5** and leaves a cost basis of **110**. Processing the buys in reverse order incorrectly realizes **−5** and leaves a cost basis of **100**.

## Decision

The [ledger](../../native/myrmeon-core/src/ledger.rs) maintains FIFO lots by strategy and inventory asset. For Binance Live Spot, the core [orders pending fills](../../native/myrmeon-core/src/spot_pending.rs) across orders within each strategy and symbol. It keeps order transaction time separate from execution time. Regular trades and SOR allocations have independent numeric sequences. Comparing the two requires execution times. A FULL transaction timestamp cannot establish execution time.

The core may insert a late buy ahead of existing lots only when it can establish execution order, all displaced lots remain intact, no account observations are unresolved, and no settled sale would change. The [settlement event](../../native/myrmeon-core/src/core.rs) records the digest of the lot to insert before in `spot_fifo_before_v1`. Replay uses that anchor and preserves the original behavior for older events without it. Insertion changes inventory order while preserving [Journal](0004-journal-as-economic-evidence.md) append order.

## Alternatives and trade-offs

Appending in arrival order lets network latency determine cost. Recomputing history after every late fill could revise realized gains and losses. The core scans affected inventory only on an out-of-order arrival. If it cannot establish that insertion is safe, it reports a conflict that requires reconciliation.

## Scope

This insertion rule applies only to Binance Live Spot. It excludes late sales and buys that would precede a settled sale. Reconciliation preserves legacy lots found in reverse order and blocks further order submission.

[ADR 0032](0032-claim-execution-order.md) applies the intact-lot principle to a separate source of ordering evidence for prediction claims.

## Verification and review

The [spot settlement tests](../../native/myrmeon-core/src/spot_settlement_tests.rs) cover reversed delivery, equal timestamps, SOR, checkpoint recovery and conflicts after a sale. Verify that replay reproduces the corrected inventory, repeated trade pages add no duplicate fills, and restart preserves the block on insertion across a settled sale.

Revisit ordering evidence and replay compatibility if a venue uses different trade numbering, retroactive changes to realized gains and losses become permissible, or the legacy replay format changes.
