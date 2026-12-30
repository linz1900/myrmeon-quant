# ADR 0211 · Separate an order observation from trading authority

Accepted for development on 30 December 2026. Extends [ADR 0024](0024-recovery-proof.md) and [ADR 0210](0210-independent-spot-limits.md). The original whole-account recovery predicate and the independent Spot portfolio proof remain in force.

[ADR 0212](0212-shared-recovery.md) extends the strategy recovery rule for an explicitly authorized continuation. It preserves the account recovery decision.

## Decision

A missing response is evidence about one original request. It cannot revoke an account, retire another contract, discharge a liability, submit a replacement or issue a grant. Keep the original writer facts, pending economic effects and worst remaining reservation until attributable evidence changes them. A failed request must leave the next request independently evaluable. The strategy controls whether to pause, replace or try a new intent.

The shared [Core decision](../../native/myrmeon-core/src/order_scope.rs) accepts ledger identities and observations. It distinguishes a clear book, identifiable retained reservations, and missing shared evidence. The last case requires evidence for the affected risk domain. It never changes STOP or the authority generation. A new request has its own identifier. A matching retry reads the existing result. Reusing an identifier with different terms fails. Equal prices and sizes do not establish identity.

The Service combines that scope with the original grant, current resource observation, journal prefix and an exact order at first write. A contract needs its own session, active allocation and lease. A manual receipt cannot supply any of them. A partial personal review never starts a worker or restores authority. Replay restores economic responsibility and leaves send permission closed until the existing recovery workflow runs. Controls, evidence changes and queued reports invalidate a permit before the first byte. No additional fee or manual approval is defined here.

## Adapter contract

1. Normalize the original identity, native reference when available, observed open orders, cumulative execution, fees, current balances, locks and relevant margin or inventory. A missing order is neither a terminal nor proof of zero execution. Continue independent reads when the point lookup is unavailable.
2. Distinguish unavailable current evidence from a contradictory identity or unexplained execution. Do not promote a partial snapshot to a complete one. A positive current-resources observation cannot pretend to supply a missing history export.
3. Charge each existing hold once to the correct owner and asset. Never credit hypothetical proceeds. Verify aggregate balances as well as individual obligations. Validate tradability on the target market independently of historical market closure.
4. Prove the same contract on every new adapter. Run the venue-independent classifier and a synthetic writer test with an unrecognized reply. Keep the original order unresolved across restart, show a different request actually reaching the peer, then show that a duplicate, changed permission and stale proof cannot produce a second write. Test a different authorized strategy independently. A classifier test alone cannot qualify a new adapter.

## Limits

A pinned witness, an unproved client range, unattributed fills, conflicting ownership, incomplete posting, missing shared collateral evidence, a lost journal prefix and real STOP or revocation are distinct constraints. This change does not fabricate a price bound, authorize a new product, automatically restart strategies or enable a personal owner to bypass an account limit. See [validation](../../VALIDATION-2.5.0.md) for actual exercises and remaining scope.
