# ADR 0178 · Reconcile a partially filled stop after cancellation

Accepted 29 December 2026. Extends the MARKET rule in [ADR 0163](0163-controlled-usdm-child-history.md) for controlled history version 2. Preserve [the pre-write checks](0176-conditional-cancel-readback.md).

## Problem

A whole-position stop can trigger, execute part of its child and have the balance canceled. In the [lost-reply experiment](../../../plans/2.5.0/evidence/engine/qa-usdm.md), the replacement Service verified the two fills and recorded one terminal. A later cold read still rejected every canceled MARKET child. Treating that child like an ordinary full close would lose the remaining position.

## Decision

Keep the existing sealed execution catalog. Extend the [controlled reader](../../native/myrmeon-runtime/src/binance/recovery/usdm_history.rs) only for a linked, reduce-only MARKET child of a triggered whole-position stop. Require a positive executed quantity strictly below activation, a CANCELED local terminal, the original position authority and all prior identity, quantity, trade and fee checks. Reject a canceled standalone MARKET, an unowned partial child, a zero execution and a request with no matching writer history. No additional network request or persisted field is needed.

The [Core query](../../native/myrmeon-core/src/risk_records.rs) reads the latest recorded operator receipt for that logical order. It requires the current attempt, the same bound native order, a proven command chain, a recorded writer start or possible delivery, exact terminal cumulative quantity and no remaining order holds. The receipt establishes only the local attempt. Evidence of its effect comes from the separately captured venue history. A writer start alone still cannot release a hold. Replaying a receipt cannot dispatch a second DELETE.

Keep the point lookup, history comparison and [account observation](../../native/myrmeon-runtime/src/binance/watch.rs) separate. A startup correcting a local order must wait for the corrected Journal before the next complete comparison. Match the residual position, its initial margin and the wallet independently. Keep the owner stopped even after complete economic reconciliation.

## Limits

This applies to a one-way synthetic peer under `controlled-usdm-history`. The production adapter, LIMIT IOC history, full-fill rules, account permissions and recovery formats are unchanged. No reconstruction of a lost original observer, unsupported strategy cancellation, absent writer proof, hedge position or external venue history. A missing or conflicting observation still requires review. [Verification](../../../plans/2.5.0/evidence/engine/partial-history.md) identifies the exact build and cases.
