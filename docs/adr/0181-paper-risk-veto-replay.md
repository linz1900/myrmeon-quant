# ADR 0181 · Verify a risk veto during stopped PAPER fee replay

Accepted 29 December 2026 for the private PAPER fee fixture. Extends [the unsent-order proof](0130-stopped-unsent-order.md) and follows [direct Spot gap handling](0180-paper-spot-book-gap.md).

## Problem

The queued writer can refuse an accepted sale when the book changes before the first byte. It records `PROVEN_NOT_SENT` with the Gateway risk-restriction digest and releases the reservation. The original stopped fee comparison recognized only a transport that returned zero bytes. A new venue terminal for a locally refused order would be fictitious.

## Decision

In [the private adapter](../../native/myrmeon-runtime/src/recovery/paper_first_adapter.rs), recognize the Gateway risk-restriction digest alongside the original zero-byte digest. Check the stored transport payload digest and event identity. Retain the same complete replay, accepted Spot sale, order, unique attempt, exact release, no writer progress, no venue identity and no outstanding observation checks. Compare all other terminals, trades and fees. The digest identifies a risk refusal. Establishing its cause requires separate evidence at the writer.

The adapter is compiled only under `test` with `paper-fee-fixtures`. The ordinary recovery check, authorization and venue protocol are unchanged. No send authority follows from this proof. Multiple unsent orders, other refusal reasons and ambiguous delivery remain outside this exception.
