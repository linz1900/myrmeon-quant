# ADR 0226 · Revalidate queued placements independently of historical reads

Accepted for development on 2026-12-31. Extends [ADR 0225](0225-reservation-overlap.md).

## Problem

An unresolved order remained fully reserved after a restart. The next manual order had sufficient coverage. A new observation reported the same balances while the gateway checked the venue allowance. Renewing the observation retired the historical Spot proof and, through the same counter, the unrelated placement permit. The gateway returned a durable refusal before writing.

## Decision

Give the historical Spot protocol and ordinary isolated placements separate validity checks. Keep the stricter Spot session, proof and observation checks. The original approved order, account, lane, grant and any Worker lease stay bound through journal confirmation and dispatch. Project the installed reservation before reviewing the placement.

Track a queued order by weak reference under the existing writer gate. When a wallet observation changes, re-evaluate the exact dependencies and current obligations. A newer timestamp alone does not revoke the order. Withdrawal of required coverage retires the affected review even if coverage returns before the first write. A fresh empty strategy decision can advance history without changing exposure.

[ADR 0227](0227-order-review-and-release.md) narrows this original rule for local order changes. Keep the pre-write generation for economic mutations and integrity failures. A lost journal session, pending delivery, changed authority, expired proof, STOP or inadequate coverage still prevents a fresh write. Recheck the order at the writer. A positive prefix changes the treatment of uncertainty and prevents a later fragment failure from establishing non-delivery.

## Consequences

A renewal visits the pending reviews. The gate owns no permanent order history. We preserve the unresolved hold, including its fee allowance. No additional account lock, automatic resend, longer timeout or exchange-specific permission is needed.

The read model can display a local refusal from a verified placement transport fact. Full replay rebuilds that evidence. Missing evidence, cancellation records and unknown outcomes cannot establish the reason. The display index has no financial authority. See [testing](../../TESTING.md).
