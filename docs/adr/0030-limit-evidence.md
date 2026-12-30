# ADR 0030 · Explicit limits, wallet scope and mark expiry

Adopted for private 2.5.0 development.

## Decision

The compatibility placeholder for an account limit is meaningful only with matching policy version and source. Preserve exact integers. A count of zero blocks admission. JSON count decoding uses the intersection of nonnegative signed 64-bit integers and the platform's unsigned index range. Desktop projections carry decimal text beyond the safe JavaScript integer range.

The [Service](../../native/myrmeon-runtime/src/service.rs) requires explicit PERSONAL wallet scope and recognized reviewed policy evidence for manual cash attribution, independently of how a cap is spelled. The [Core ownership check](../../native/myrmeon-core/src/account_observations.rs) remains mandatory. An absent scope or ambiguous owner cannot authorize attribution. No limit value grants permission.

Task turnover is independent of principal. Omission imposes no turnover cap, zero permits no positive turnover and new or renewed terms require an unsigned decimal below `999999999999999999.99999999` with at most eight fractional digits. Only recovery may read previously committed higher limits. Reapplying the new input ceiling to history could prevent an existing account from reopening.

[Loss valuation](../../native/myrmeon-runtime/src/service/protection/loss.rs) binds each new asset to its Core instrument at publication and reconstructs that mapping on reset. Conflicting bindings block. Missing prices stay unknown. The earliest present expiry includes the largest representable time. Absence never waives valuation validity, latches or durability.

## Evidence and reconsideration

See [policy and desktop cases](../../../plans/2.5.0/evidence/phase4/limits.md) and [native integration](../../../plans/2.5.0/evidence/joined.md). Revisit when changing the policy schema, the scope of a wallet, supported arithmetic or route identity. Actual installed IPC and process recovery require their own evidence.
