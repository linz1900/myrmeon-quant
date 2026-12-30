# ADR 0159 · Retire queued placements across a capital risk change

29 December 2026 · Private development · Related to [cancellation ownership](0012-desk-cancellation.md) and [controlled independent sales](0051-independent-spot-sale.md)

## Context

A queued capital-backed strategy order could survive a complete account restriction and recovery between the queue decision and the first transport write. The previous writer checked the live block flag, the set of unobserved attempts and the strategy lease. After a block cleared, all three could look as they did at enqueue. Personal requests already carried the account revision. A second problem appeared in the [concurrent order comparison](../../../plans/2.5.0/evidence/engine/competing-orders.md). A current restriction with a matching active lease produced the same diagnostic as expired authority.

## Decision

Capture the existing in-memory account risk revision in the [gateway queue grant](../../native/myrmeon-runtime/src/gateway.rs) under the writer lock. A separate personal flag retains the existing deadline and cancel behavior. A change to the capital block flag or removal of a previously unobserved send attempt advances the revision. An outstanding attempt continues to block the shared funds. A leased placement must match both the lease and the captured revision at dequeue and at the first write. A new placement receives the current revision and still needs its own existing authorization and risk checks. Observing a transport fact does not establish settlement.

An otherwise valid capital lease facing a capital restriction, pending observation or intervening revision yields RISK_RESTRICTED. An absent, mismatched, closed or expired required lease still yields STRATEGY_AUTHORIZATION_EXPIRED. These existing wire digests remain readable. Never recompute the reason of a historical fact. Cancellation keeps its existing authority checks. The isolated independent-sale exception still requires its own proof and can only bypass the current level of the general block as previously defined.

## Scope

There is no new prompt, persistent grant, schema or migration. The revision belongs to the active gateway. It does not identify equivalent accounts across processes or provide an independent witness. Only an attempt with no bytes sent can receive a new refusal. A possible previous delivery remains possible. The [writer regressions](../../native/myrmeon-runtime/src/service/capital_gateway_tests.rs) compare a restored block and an observed partial transport failure with a fresh order under the same lease.
