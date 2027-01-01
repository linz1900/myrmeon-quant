# ADR 0223 · Keep a contract review current across idle decisions

Accepted for development on 2026-12-31. Extends [ADR 0221](0221-strategy-membership.md) and [ADR 0222](0222-controlled-desk-owner.md).

## Observation

In a packaged controlled prediction run, Worker A placed one order and then returned zero shares. A review for Worker B began at financial revision 20. By revision 23 the journal contained only intervening accepted decisions without orders. The unchanged confirmation failed because the service hashed the latest revision.

## Decision

Use the active writer's existing contiguous interval of accepted NoOrder decisions. Each step must advance the revision by one, match the risk domain, have an accepted receipt at that revision and contain no order references. Keep the exact preflight revision for the confirmation digest only while the current revision equals it or that interval covers every intervening revision. Use the same test for worker input freshness. Preserve the existing personal-book requirement for worker input checks.

Keep the original command, grant, authorization generation, nonce or PAPER approval, lifetime and writer checks. A cancellation, order, funding change, gap or absent proof cannot extend the interval. A new writer has no previous review. A return to an earlier cash balance cannot repair a gap. Order admission and first write still recheck the current conditions. The principal posting review still uses the exact ledger revision.

## Consequences

An idle strategy no longer forces an unrelated contract activation to race the next market tick. The journal and checkpoint format do not change. The desktop never confirms a changed contract automatically. A real change can still require a new review. See [testing](../../TESTING.md).
