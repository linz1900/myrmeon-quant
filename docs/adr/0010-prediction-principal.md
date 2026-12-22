# ADR 0010 Prediction principal and active contract budgets

> Historical decision. [Current cash book rules](../cash-books.md) supersede the funding, contract and profit terms below.

**English** · [简体中文](0010-prediction-principal_CN.md)

Adopted in source on 2026-12-20. Extends the personal principal scope of [ADR 0007](0007-desktop-funding-reviews.md). Installation and publication are pending.

## Decision

Keep one account ledger, owner service, Journal and funding page. The original authority fixed the source to Binance Spot. Relaxing the venue check alone could allow another product to reuse that authority. Match account, mode, venue, product and settlement asset together. Support the original Binance Spot scope and eligible personal Polymarket pUSD prediction accounts. Principal authority grants no strategy activation, risk changes, delegation or order permission.

The [capital core](../../native/myrmeon-core/src/core_capital.rs) rejects new top-ups to a revolving allocation with an active contract at preview and submission, even when flat. Both markets follow this rule. Historical events retain their replay semantics and retries recover original receipts. End the original contract and clear obligations before separately confirming an increase. A new contract needs its own approval. Neither order reservations nor losses trigger automatic replenishment.

[Account monitoring](../../native/myrmeon-runtime/src/service/protection.rs) checks external holds, fee bounds, current observations and internal balances. Once principal has been authorized, a wallet delta alone cannot credit the manual book. Unattributed differences block transfers while revocation remains possible. [Redemption](../../native/myrmeon-core/src/prediction_redemption.rs) uses share ownership and each owner’s realized result to update principal losses and spending capacity. Wallet totals cannot establish strategy earnings.

## Evidence and limits

See the [recovery tests](../../native/myrmeon-core/tests/capital_management/desk/poly_recovery.rs) and [validation](../../VALIDATION-2.3.1.md). Redemption tests use simulated strategies. Automatic contract funding, strategy activation under a personal principal grant and automatic on-chain transfer identification remain out of scope. Any future contract-to-book link must separately verify amount, authority and failure recovery to prevent duplicate transfers.
