# ADR 0137 · Require full funding history in a complete wallet statement

28 December 2026 · Accepted for private development

## Context

Two owners can receive equal and opposite funding payments. Account cash, positions and collateral then agree even if a later statement omits both payments. The native income reader checks overlap. The wallet reader used to exempt payments from that reader. This made reconciliation depend on which reader learned a payment first.

## Decision

Require a complete account statement to cover every funding payment already booked. Compare its original identity, terms and owner. The native reader may have added an internal strategy label that an independent statement lacks. An explicit conflicting label invalidates the match.

Before posting new funding from the statement, check the covered range, prior payments, duplicate identities and proposed owner for each new row. Stage the affected cash balances and owner totals. For a managed USD-M account with native income tracking, new payment IDs must be positive canonical decimal integers and times must fall on millisecond boundaries. Reconcile the resulting quote total including collateral against the statement. Publish the new funding rows only after this check. Other settlement kinds retain their own rules. A disputed statement keeps realized performance incomplete even if a later income poll succeeds.

## Boundaries

Keep the original per-payment Journal and checkpoint formats. The batch check governs admission of new wallet funding. It does not rewrite historical IDs, combine all account events into one storage transaction or infer payments from rates. A statement can disprove continuity for known IDs. It cannot establish that an unseen payment has never existed.

[Controlled evidence](../../../plans/2.5.0/evidence/engine/funding-history.md) · [Implementation](../../native/myrmeon-core/src/account_observations.rs)
