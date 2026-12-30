# ADR 0216 · Reuse free settlement cash after contract expiry

Extended by [ADR 0217](0217-contract-cash.md) for early termination and grant revocation.

Extends [ADR 0212](0212-shared-recovery.md). A placement lease and a cash contribution have different lifetimes.

## Decision

Close the recorded generation using the owner clock and replay its event. A locally restored writer with scoped readiness can close a generation while history checks continue. Revolving allocations retain their existing closed generation. Fixed books record the closed contract identity in the checkpoint until replacement.

[Core](../../native/myrmeon-core/src/shared_cash.rs) exposes settled free quote of retired books to the original desk and eligible continuous participants in the same economic domain. An expired delegation cannot place orders. Revocation, outstanding postings, unsettled liabilities, account controls and task limits remain effective. Active dedicated allocations stay private. A closed generation stays closed when a grant changes or an inactive allocation is adjusted.

Pool availability is immediate. Physical postings occur on demand with the journaled reservation. This avoids a second transfer during restart, preserves principal attribution and keeps late fills attached to their original order. Only released cash joins the pool. Reserved fees, open inventory and margin stay with their owners. Do not add per-owner spending ceilings or treat this as an external transfer, a principal refund or an extension of an expired agreement.
