# ADR 0140 · Read one version of a contract's trading history

28 December 2026 · Accepted for private development. Extends [ADR 0138](0138-order-attribution.md).

## Context

A late fill can arrive after a strategy starts a new contract on the same account. Each section of the desktop history is a separate request. If the Journal advances, even two correctly scoped pages can disagree on the amount filled.

## Decision

Start at the order's verified original contract and receipt. Keep the account, strategy, allocation, grant and contract binding through the bridge. In the [page reader](../../desktop/src/pages/lane/contractPage.ts), pin the stream, durable prefix, digest, financial revision and strategy version across sections and pages. Require the expected coverage, offsets, counts and unique row identities. Check that the original order occurs by the end of the order list.

Keep order and fill totals specific to that contract. Label the decision view as accepted and rejected decisions only. It has no assured total. Suppress the page if the scope or Journal changes. A deliberate refresh rechecks the original selection and starts again at the first order page. Keep all actions in this view read-only.

[ADR 0154](0154-spot-contract-settlements.md) extends the order page with optional original Spot settlements at this same revision.

## Consequences

Active accounts can require another read during pagination. A missing receipt leaves the account attribution visible with an unavailable status. Keep the account browser and personal controls separate. Transfer attribution, ownership of open positions, aggregate charges and outstanding obligations require their own evidence. See the [two-version test](../../../plans/2.5.0/evidence/engine/contract-ledger.md).
