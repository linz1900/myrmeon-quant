# ADR-0162 · Check cancellation history before carrying a resting reservation

Accepted 29 December 2026 for local development. Extends [ADR 0064](0064-revoked-desk-cash-exit.md) and [ADR 0161](0161-native-cancel-tails.md).

## Reason

A recorded pending DELETE already prevented an open reservation from qualifying as confirmed. If a strategy reached the venue but lost the decision before Journal acknowledgment, the recovered order could still have a native ID, a valid contract owner, a balanced reservation and no recorded attempt. The order-level restriction prevented a duplicate cancellation. The capital check looked only at recorded attempts, allowing the same order to satisfy the reservation rule.

## Decision

Use the Core uncertainty record in `confirmed_capital_order`. An affected reservation cannot support a replacement contract, a movement requiring a reconciled source book or the sibling exception for a revoked desk return. Keep the original order, historical approval and contract generation visible. Preserve the full reservation and unrelated ledger postings. The existing current approval, source flatness, expiry and durable confirmation rules still apply. A pending return receives no new privilege. No additional prompt, operator credential or account-wide STOP is introduced.

## Compatibility

No additional fields or event kinds. Apply the same rule during capital event replay. If replay encounters a formerly accepted movement that depended on a now-unverified reservation, stop for reconciliation. Preserve the original history. This change cannot retroactively adjudicate old snapshots or recover missing venue events. The [controlled comparison](../../../plans/2.5.0/evidence/engine/cancel-remainder.md) separates capital tests from loopback transport evidence.
