# ADR 0006 — Revalue strategies at zero equity after transfer confirmation

> Historical decision. [Current cash book rules](../cash-books.md) supersede the funding, contract and profit terms below.

**English** · [简体中文](0006-zero-equity-valuation_CN.md)

**Status** — Retrospective. G01 was fixed on 2026-12-20 in `29c17a1`. Acceptance testing covered controlled spot transfers only.

## Context

Persisted risk records blocked full withdrawals and splits of the entire balance, even in statistics-only mode or below the loss limits. Pending transfers could temporarily leave cash unavailable for valuation. Without a fresh valuation after confirmation, a strategy that reached zero equity could remain unpriced.

## Decision

- [Risk checks](../../native/myrmeon-core/src/risk_records.rs) distinguish current loss readings from past cancellation receipts. The [transfer service](../../native/myrmeon-runtime/src/service/capital.rs) checks current risk evidence for the source and each target. A triggered limit, outstanding settlement obligation or incomplete evidence still blocks the transfer.
- Once the journal acknowledges the transfer and releases the cash, the [valuation module](../../native/myrmeon-runtime/src/service/protection/loss.rs) recomputes equity from the updated ledger for events that affect valuation. This applies in both statistics-only mode and loss protection mode. The calculation counts each cash flow once.
- For a strategy with an established valuation basis and verified cash, use the amount withdrawn to assess risk immediately before recording zero equity. With no outflow, evaluate a total loss against the limits. Reinvestment preserves the historical peak, daily loss and any latched restrictions.

## Trade-offs and limits

Clearing risk history would let reinvestment bypass protection. Waiting for durable valuation evidence can delay the next transfer. If a crash leaves only the capital event on disk, recovery retains the `INCOMPLETE_RISK_PREFIX` restriction. A fresh market price cannot reconstruct the missing pre-crash evidence.

## Verification and review

The [core tests](../../native/myrmeon-core/tests/capital_management/desk.rs) matching `desk_loss_evidence` cover cancellation history and incomplete records. The [runtime test](../../native/myrmeon-runtime/src/service/operator_sim_tests.rs) `revolving_exit_with_loss_replays_protection_and_requires_flat_inventory` covers full withdrawals, full splits, triggered limits and crash recovery. After a fee of 0.008 on an initial 80, the strategy can withdraw 79.992 or transfer 39.996 to each of two recipients. Reinvesting 19.998 leaves daily loss at 0.008 and drawdown at one basis point.

Recheck zero-equity handling and crash recovery before supporting margin or negative equity, or changing the order of journal confirmation, cash release and risk record persistence.
