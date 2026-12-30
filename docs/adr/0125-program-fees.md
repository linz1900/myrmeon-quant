# ADR 0125 · Fee observations for strategy fills

Accepted for private simulation on 28 December 2026. Extends [reported execution fees](0107-reported-covered-fees.md), [the isolated Worker](0121-isolated-program-worker.md), [PAPER pause](0122-covered-paper-pause.md) and [publication inspection](0124-publication-inspection.md).

## Problem

A strategy may sell a delivered lot before receiving the final cost of its purchase. Treating a late charge as a price update can trigger a second decision. Treating an estimated hold as final loses the difference and can overstate spending power. Two synthetic runs can also reuse the same order number and execution ordinal at different prices.

## Decision

Use the explicit pair `local-covered-program/3` and `reported-ioc/1`. Keep the warmup, native rules and risk controls of version 2. Only a visible book can trigger the policy. The owner accepts a clock or a fee observation as well. An input cannot supply an order or cancellation.

Scope each synthetic execution to the original schedule, generated order, execution ordinal, intent digest, price, quantity and execution time. The existing delivery reference also binds mode, venue, wallet and listing. This identifies the economic execution within a simulation. It cannot authenticate an external source or distinguish identical executions in two copies of the same simulation.

The owner checks the delivery, order, strategy, asset, fee ID and predecessor. It applies a signed difference once and releases the associated estimate. A confirmed zero is an observation. An identical repeat carries no change. The Worker records only queued admissions and a per-binding fee projection. The projection contains a count, last changed input, signed cumulative amount and chained digest. Its active receipt also commits to the per-order change counts. A no-order decision may advance an accepted cursor but cannot establish a fee admission. The Worker sees a digest of the owner's observation and relies on the owner for execution and charge verification.

During a clean pause or STOP, require an empty arrival queue before any passive processing. Permit exact charges on prior fills. A stopped clock also requires outstanding delivery. Rebuild admissions and fee state from verified inputs when starting an authorized successor. Leave the earlier receipt untouched. Inspection can reproduce the same observation without publishing a successor. Keep existing command gates, the old synthetic identities and the earlier result schemas.

## Limits

History and frame size remain bounded. The observation protocol does not authorize any external callback, live order, takeover or automatic resume. Shared managed Spot and the isolated dated owner have different admission rules.

[Procedure](../../TESTING.md#strategy-fee-observations) · [Evidence](../../../plans/2.5.0/evidence/engine/program-fees.md)
